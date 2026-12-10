//! Model resolution and resumable HuggingFace Hub auto-download for Qwen3-TTS.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use serde_json::Value;

pub const MODEL_0_6B_REPO: &str = "Qwen/Qwen3-TTS-12Hz-0.6B-Base";
pub const MODEL_0_6B_DIR: &str = "Qwen3-TTS-12Hz-0.6B-Base";
pub const MODEL_1_7B_REPO: &str = "Qwen/Qwen3-TTS-12Hz-1.7B-Base";
pub const MODEL_1_7B_DIR: &str = "Qwen3-TTS-12Hz-1.7B-Base";

/// Files required for `qwen_tts::model::loader::ModelLoader` + `TextProcessor`.
pub const CORE_FILES: &[&str] = &[
    "config.json",
    "model.safetensors",
    "vocab.json",
    "merges.txt",
    "tokenizer_config.json",
    "speech_tokenizer/config.json",
    "speech_tokenizer/model.safetensors",
];

/// Additional files fetched when present on HuggingFace Hub.
pub const OPTIONAL_FILES: &[&str] = &["generation_config.json", "tokenizer.json"];

/// Resolved model directory and metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedModel {
    pub dir: PathBuf,
    pub hf_repo: Option<String>,
    pub is_finetuned: bool,
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Resolve which Qwen3-TTS model directory to use for a corpus.
///
/// Priority:
/// 1. `<corpus_dir>/voice/model/config.json` (merged fine-tuned model)
/// 2. `YTP_QWEN_MODEL_DIR` env var
/// 3. `<data_dir>/models/Qwen3-TTS-12Hz-{0.6B|1.7B}-Base`
pub fn resolve_model_dir(
    data_dir: &Path,
    corpus_dir: &Path,
    voice_manifest: Option<&Value>,
) -> ResolvedModel {
    let finetuned_dir = corpus_dir.join("voice").join("model");
    if finetuned_dir.join("config.json").is_file() {
        return ResolvedModel {
            dir: finetuned_dir,
            hf_repo: None,
            is_finetuned: true,
        };
    }

    if let Some(custom_dir) = env_non_empty("YTP_QWEN_MODEL_DIR") {
        return ResolvedModel {
            dir: PathBuf::from(custom_dir),
            hf_repo: None,
            is_finetuned: false,
        };
    }

    let want_1_7b = voice_manifest
        .and_then(|v| v.get("model_size"))
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("1.7b"))
        || env_non_empty("YTP_QWEN_MODEL").is_some_and(|s| s.eq_ignore_ascii_case("1.7b"));

    let (dir_name, repo) = if want_1_7b {
        (MODEL_1_7B_DIR, MODEL_1_7B_REPO)
    } else {
        (MODEL_0_6B_DIR, MODEL_0_6B_REPO)
    };

    ResolvedModel {
        dir: data_dir.join("models").join(dir_name),
        hf_repo: Some(repo.to_string()),
        is_finetuned: false,
    }
}

/// Returns true when the local model directory has the essential weights and configs.
pub fn is_model_ready(dir: &Path) -> bool {
    let has_core_weights = dir.join("config.json").is_file()
        && dir.join("model.safetensors").is_file()
        && dir.join("speech_tokenizer/config.json").is_file()
        && dir.join("speech_tokenizer/model.safetensors").is_file();
    let has_text_tokenizer = dir.join("tokenizer.json").is_file()
        || (dir.join("vocab.json").is_file() && dir.join("merges.txt").is_file());
    has_core_weights && has_text_tokenizer
}

/// Ensure the resolved model exists locally, downloading from HuggingFace Hub if needed.
pub fn ensure_model_downloaded(resolved: &ResolvedModel) -> Result<PathBuf> {
    if is_model_ready(&resolved.dir) {
        return Ok(resolved.dir.clone());
    }

    let Some(repo) = resolved.hf_repo.as_deref() else {
        bail!(
            "Qwen3-TTS model directory {} is missing required files (config.json, model.safetensors, speech_tokenizer/*, tokenizer)",
            resolved.dir.display()
        );
    };

    std::fs::create_dir_all(&resolved.dir).with_context(|| {
        format!(
            "failed to create model directory {}",
            resolved.dir.display()
        )
    })?;

    tracing::info!(
        repo = repo,
        dir = %resolved.dir.display(),
        "downloading Qwen3-TTS model files from HuggingFace Hub"
    );

    for rel in CORE_FILES {
        download_file(repo, &resolved.dir, rel, true)?;
    }
    for rel in OPTIONAL_FILES {
        let _ = download_file(repo, &resolved.dir, rel, false);
    }

    if !is_model_ready(&resolved.dir) {
        bail!(
            "downloaded Qwen3-TTS model at {} is still missing required files",
            resolved.dir.display()
        );
    }

    Ok(resolved.dir.clone())
}

fn download_file(repo: &str, model_dir: &Path, rel_path: &str, required: bool) -> Result<()> {
    let dest = model_dir.join(rel_path);
    if dest.is_file() {
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let part = PathBuf::from(format!("{}.part", dest.display()));
    let url = format!("https://huggingface.co/{repo}/resolve/main/{rel_path}");

    tracing::info!(file = rel_path, url = %url, "fetching model file");

    let mut cmd = Command::new("curl");
    cmd.args([
        "-fsSL",
        "-C",
        "-",
        "--retry",
        "3",
        "--retry-delay",
        "2",
        "-o",
    ])
    .arg(&part)
    .arg(&url);

    if let Some(token) = env_non_empty("HF_TOKEN").or_else(|| env_non_empty("HUGGING_FACE_HUB_TOKEN"))
    {
        cmd.args(["-H", &format!("Authorization: Bearer {token}")]);
    }

    let output = cmd
        .output()
        .with_context(|| format!("failed to invoke curl to download {url}"))?;

    if !output.status.success() {
        let _ = std::fs::remove_file(&part);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if required {
            bail!(
                "curl failed downloading {url} (status {}): {}",
                output.status,
                stderr.trim()
            );
        } else {
            tracing::debug!(
                file = rel_path,
                err = stderr.trim(),
                "optional model file not fetched"
            );
            return Ok(());
        }
    }

    std::fs::rename(&part, &dest).with_context(|| {
        format!(
            "failed to rename {} -> {}",
            part.display(),
            dest.display()
        )
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolve_prefers_finetuned_model() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let corpus_dir = tmp.path().join("corpus");
        let ft_dir = corpus_dir.join("voice/model");
        std::fs::create_dir_all(&ft_dir).unwrap();
        std::fs::write(ft_dir.join("config.json"), "{}").unwrap();

        let r = resolve_model_dir(&data_dir, &corpus_dir, None);
        assert!(r.is_finetuned);
        assert_eq!(r.dir, ft_dir);
        assert!(r.hf_repo.is_none());
    }

    #[test]
    fn resolve_selects_0_6b_or_1_7b_from_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let corpus_dir = tmp.path().join("corpus");

        let r0 = resolve_model_dir(&data_dir, &corpus_dir, None);
        assert!(!r0.is_finetuned);
        assert_eq!(r0.dir, data_dir.join("models").join(MODEL_0_6B_DIR));
        assert_eq!(r0.hf_repo.as_deref(), Some(MODEL_0_6B_REPO));

        let manifest = json!({ "model_size": "1.7b" });
        let r1 = resolve_model_dir(&data_dir, &corpus_dir, Some(&manifest));
        assert!(!r1.is_finetuned);
        assert_eq!(r1.dir, data_dir.join("models").join(MODEL_1_7B_DIR));
        assert_eq!(r1.hf_repo.as_deref(), Some(MODEL_1_7B_REPO));
    }

    #[test]
    fn is_model_ready_checks_required_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        assert!(!is_model_ready(dir));

        std::fs::create_dir_all(dir.join("speech_tokenizer")).unwrap();
        std::fs::write(dir.join("config.json"), "{}").unwrap();
        std::fs::write(dir.join("model.safetensors"), "x").unwrap();
        std::fs::write(dir.join("speech_tokenizer/config.json"), "{}").unwrap();
        std::fs::write(dir.join("speech_tokenizer/model.safetensors"), "x").unwrap();
        assert!(!is_model_ready(dir));

        std::fs::write(dir.join("vocab.json"), "{}").unwrap();
        std::fs::write(dir.join("merges.txt"), "").unwrap();
        assert!(is_model_ready(dir));
    }
}
