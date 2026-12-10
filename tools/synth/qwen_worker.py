#!/usr/bin/env python3
"""
Qwen3-TTS-12Hz CPU quantized inference worker for ytp-machine.

Supports two modes:
  1. One-shot stdin -> stdout JSON mode (default, for YTP_SYNTH_CMD):
       echo '{"text":"hello","corpus_dir":"/path/to/corpus"}' | ./qwen_worker.py
  2. Persistent HTTP server mode (--serve 127.0.0.1:8799):
       ./qwen_worker.py --serve 127.0.0.1:8799 --quantize int8 --threads 6
     Exposes GET /health and POST /generate with warm model + LoRA + prompt cache.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import random
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

MODEL_MAP = {
    "0.6b": "Qwen/Qwen3-TTS-12Hz-0.6B-Base",
    "1.7b": "Qwen/Qwen3-TTS-12Hz-1.7B-Base",
}

DEFAULT_LORA_TARGET_MODULES = [
    "q_proj",
    "k_proj",
    "v_proj",
    "o_proj",
    "gate_proj",
    "up_proj",
    "down_proj",
]

SAMPLE_RATE = 24000
TAG_RE = re.compile(r"(\[[A-Za-z0-9_.\-= ]+\]|\*[A-Za-z0-9_ ]+\*)")
WORD_ANNOT_RE = re.compile(r"(\^(?:[+-]?\d+|[A-Ga-g][#b]?\d))?(?:\{[^}]*\})?")
PAUSE_NAMES = {"pause", "break", "sil", "silence"}


def resolve_model_id(model_arg: str) -> str:
    key = (model_arg or "0.6b").strip().lower()
    return MODEL_MAP.get(key, model_arg.strip())


def _import_runtime():
    missing: List[str] = []
    for mod, pkg in [
        ("numpy", "numpy"),
        ("soundfile", "soundfile"),
        ("torch", "torch"),
        ("qwen_tts", "qwen-tts"),
        ("peft", "peft"),
        ("safetensors", "safetensors"),
    ]:
        try:
            __import__(mod)
        except ImportError:
            missing.append(pkg)
    if missing:
        raise RuntimeError(
            "Missing Qwen3-TTS inference dependencies: "
            + ", ".join(missing)
            + ". Install with:\n"
            + "  pip install -r tools/synth/requirements-cpu.txt"
        )

    import numpy as np
    import soundfile as sf
    import torch

    return np, sf, torch


def _apply_cpu_tuning(torch: Any, threads: int) -> None:
    if threads > 0:
        torch.set_num_threads(threads)
        try:
            torch.set_num_interop_threads(max(1, min(2, threads // 2)))
        except RuntimeError:
            pass


def _quantize_talker_int8(torch: Any, talker: Any) -> Any:
    quant_fn = None
    if hasattr(torch, "ao") and hasattr(torch.ao, "quantization"):
        quant_fn = getattr(torch.ao.quantization, "quantize_dynamic", None)
    if quant_fn is None and hasattr(torch, "quantization"):
        quant_fn = getattr(torch.quantization, "quantize_dynamic", None)
    if quant_fn is None:
        return talker
    return quant_fn(talker, {torch.nn.Linear}, dtype=torch.qint8)


class QwenRuntimeCache:
    """Thread-safe cache for warm base/LoRA models and voice-clone prompts."""

    def __init__(self, default_model: str, quantize: str, threads: int) -> None:
        self.default_model = resolve_model_id(default_model)
        self.quantize = quantize
        self.threads = threads
        self._lock = threading.RLock()
        self._models: Dict[Tuple[str, str, float, str], Any] = {}
        self._prompts: Dict[Tuple[str, str, str, float, str], List[Any]] = {}
        self._tuned = False

    def loaded_keys(self) -> List[str]:
        with self._lock:
            return [f"{m} (adapter={Path(a).name if a else 'none'}, q={q})" for (m, a, _, q) in self._models]

    def get_model(
        self,
        model_id: str,
        adapter_path: Optional[Path],
        lora_cfg_dict: Optional[Dict[str, Any]],
    ) -> Tuple[Any, bool]:
        np, sf, torch = _import_runtime()
        del np, sf

        with self._lock:
            if not self._tuned:
                _apply_cpu_tuning(torch, self.threads)
                self._tuned = True

            adapter_str = str(adapter_path) if (adapter_path and adapter_path.is_file()) else ""
            adapter_mtime = adapter_path.stat().st_mtime if adapter_str else 0.0
            key = (model_id, adapter_str, adapter_mtime, self.quantize)
            if key in self._models:
                return self._models[key], bool(adapter_str)

            # Evict stale entries for same (model_id, adapter_str) with older mtimes.
            stale = [k for k in self._models if k[0] == model_id and k[1] == adapter_str and k != key]
            for k in stale:
                del self._models[k]

            from qwen_tts import Qwen3TTSModel

            device = "cuda:0" if torch.cuda.is_available() else "cpu"
            dtype = torch.bfloat16 if (device.startswith("cuda") and torch.cuda.is_bf16_supported()) else torch.float32

            load_kwargs: Dict[str, Any] = {"dtype": dtype}
            if device.startswith("cuda"):
                load_kwargs["device_map"] = device

            qwen = Qwen3TTSModel.from_pretrained(model_id, **load_kwargs)

            has_lora = False
            if adapter_str:
                from peft import LoraConfig, get_peft_model, set_peft_model_state_dict
                from safetensors.torch import load_file

                cfg_data = dict(lora_cfg_dict or {})
                lora_cfg = LoraConfig(
                    r=int(cfg_data.get("r", 16)),
                    lora_alpha=int(cfg_data.get("lora_alpha", 32)),
                    lora_dropout=float(cfg_data.get("lora_dropout", 0.0)),
                    bias=str(cfg_data.get("bias", "none")),
                    target_modules=list(cfg_data.get("target_modules", DEFAULT_LORA_TARGET_MODULES)),
                )
                peft_talker = get_peft_model(qwen.model.talker, lora_cfg)
                state_dict = load_file(adapter_str, device="cpu")
                set_peft_model_state_dict(peft_talker, state_dict)
                qwen.model.talker = peft_talker.merge_and_unload()
                has_lora = True

            qwen.model.eval()
            if device == "cpu" and self.quantize == "int8":
                qwen.model.talker = _quantize_talker_int8(torch, qwen.model.talker)

            self._models[key] = qwen
            return qwen, has_lora

    def get_prompt(
        self,
        qwen: Any,
        corpus_dir: Path,
        tone_key: str,
        ref_wav: Path,
        ref_text: str,
    ) -> List[Any]:
        with self._lock:
            mtime = ref_wav.stat().st_mtime
            key = (str(corpus_dir), tone_key, str(ref_wav), mtime, ref_text)
            if key in self._prompts:
                return self._prompts[key]

            xvec_only = not bool(ref_text.strip())
            prompt_items = qwen.create_voice_clone_prompt(
                ref_audio=str(ref_wav),
                ref_text=ref_text if not xvec_only else None,
                x_vector_only_mode=xvec_only,
            )
            self._prompts[key] = prompt_items
            return prompt_items


def _load_voice_manifest(corpus_dir: Path) -> Dict[str, Any]:
    vjson = corpus_dir / "voice" / "voice.json"
    if vjson.is_file():
        try:
            data = json.loads(vjson.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                return data
        except Exception:
            pass
    return {}


def _load_adapter_config(corpus_dir: Path, manifest: Dict[str, Any]) -> Optional[Dict[str, Any]]:
    acfg = corpus_dir / "voice" / "adapter_config.json"
    if acfg.is_file():
        try:
            data = json.loads(acfg.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                return data
        except Exception:
            pass
    lcfg = manifest.get("lora_config")
    return lcfg if isinstance(lcfg, dict) else None


def _resolve_reference_clip(
    corpus_dir: Path, manifest: Dict[str, Any], requested_tone: str
) -> Tuple[str, Path, str]:
    voice_dir = corpus_dir / "voice"
    refs_dir = voice_dir / "refs"
    refs_map = manifest.get("refs") if isinstance(manifest.get("refs"), dict) else {}

    tone_raw = (requested_tone or "auto").strip()
    tone_norm = tone_raw[4:] if tone_raw.lower().startswith("ref_") else tone_raw
    tone_norm = tone_norm.lower() or "auto"

    candidates = [tone_raw, tone_norm, f"ref_{tone_norm}", "auto", "ref_auto"]
    for key in candidates:
        entry = refs_map.get(key)
        if isinstance(entry, dict) and entry.get("audio"):
            p = voice_dir / str(entry["audio"])
            if p.is_file():
                return tone_norm, p, str(entry.get("text") or "").strip()

    # Check wav files directly in voice/refs/.
    if refs_dir.is_dir():
        for name in [f"{tone_raw}.wav", f"ref_{tone_norm}.wav", f"{tone_norm}.wav", "ref_auto.wav", "auto.wav"]:
            p = refs_dir / name
            if p.is_file():
                stem = p.stem
                meta = refs_map.get(stem) or refs_map.get(stem.removeprefix("ref_")) or {}
                txt = str(meta.get("text") or "").strip() if isinstance(meta, dict) else ""
                return stem.removeprefix("ref_"), p, txt

        wavs = sorted(refs_dir.glob("*.wav"))
        if wavs:
            p = wavs[0]
            return p.stem.removeprefix("ref_"), p, ""

    raise FileNotFoundError(
        f"No reference audio found in {refs_dir}. Run:\n"
        f"  python3 tools/synth/train_qwen_voice.py --corpus {corpus_dir} --mine-only"
    )


def _strip_word_annotations(segment_text: str) -> str:
    tokens = segment_text.split()
    cleaned: List[str] = []
    for tok in tokens:
        m = re.match(r'^([\"\'(\[{]*)(.*?)([,.;:!?\"\')\]}]*)$', tok)
        if not m:
            cleaned.append(tok)
            continue
        lead, core, trail = m.groups()
        core = WORD_ANNOT_RE.sub("", core)
        if core:
            cleaned.append(f"{lead}{core}{trail}")
    return " ".join(cleaned)


def _parse_segments(text: str) -> List[Dict[str, Any]]:
    segments: List[Dict[str, Any]] = []
    pos = 0
    for m in TAG_RE.finditer(text):
        before = text[pos : m.start()].strip()
        if before:
            clean = _strip_word_annotations(before)
            if clean:
                segments.append({"kind": "speech", "text": clean})

        raw_tag = m.group(0)
        if raw_tag.startswith("[") and raw_tag.endswith("]"):
            inner = raw_tag[1:-1].strip()
        else:
            inner = raw_tag[1:-1].strip()

        if "=" in inner:
            name, val = inner.split("=", 1)
            name = name.strip().lower()
            try:
                dur = max(0.05, min(10.0, float(val.strip())))
            except ValueError:
                dur = 0.45
        else:
            name = inner.strip().lower()
            dur = 0.45

        if name in PAUSE_NAMES:
            segments.append({"kind": "pause", "duration": dur})
        else:
            segments.append({"kind": "noise", "tag": name})
        pos = m.end()

    tail = text[pos:].strip()
    if tail:
        clean = _strip_word_annotations(tail)
        if clean:
            segments.append({"kind": "speech", "text": clean})

    return segments


def _extract_noise_clip(
    corpus_dir: Path, tag_name: str, np: Any, sf: Any
) -> Optional[Any]:
    db_path = corpus_dir / "corpus.db"
    if not db_path.is_file():
        return None
    if shutil.which("ffmpeg") is None:
        return None

    conn = sqlite3.connect(str(db_path))
    conn.row_factory = sqlite3.Row
    try:
        has_table = conn.execute(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='noise_clips'"
        ).fetchone()
        if not has_table:
            return None

        row = conn.execute(
            "SELECT start_time, end_time, source_file FROM noise_clips WHERE LOWER(word) = ? ORDER BY RANDOM() LIMIT 1",
            (tag_name.lower(),),
        ).fetchone()
        if row is None:
            row = conn.execute(
                "SELECT start_time, end_time, source_file FROM noise_clips WHERE LOWER(word) LIKE ? ORDER BY RANDOM() LIMIT 1",
                (f"%{tag_name.lower()}%",),
            ).fetchone()
        if row is None:
            return None

        start = float(row["start_time"])
        end = float(row["end_time"])
        raw_src = str(row["source_file"])
    finally:
        conn.close()

    if end <= start or (end - start) > 6.0:
        return None

    p = Path(raw_src)
    src = p if p.is_absolute() else (corpus_dir / p)
    if not src.is_file():
        src = corpus_dir / "downloads" / p.name
    if not src.is_file():
        return None

    with tempfile.NamedTemporaryFile(suffix=".wav", delete=False) as tf:
        tmp_wav = Path(tf.name)
    try:
        cmd = [
            "ffmpeg",
            "-y",
            "-v",
            "error",
            "-ss",
            f"{max(0.0, start):.3f}",
            "-t",
            f"{(end - start):.3f}",
            "-i",
            str(src),
            "-vn",
            "-ac",
            "1",
            "-ar",
            str(SAMPLE_RATE),
            "-c:a",
            "pcm_s16le",
            str(tmp_wav),
        ]
        res = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        if res.returncode != 0 or not tmp_wav.is_file():
            return None
        wav, sr = sf.read(str(tmp_wav), dtype="float32", always_2d=False)
        if wav.ndim > 1:
            wav = wav.mean(axis=-1)
        if sr != SAMPLE_RATE or len(wav) == 0:
            return None
        return wav.astype(np.float32)
    finally:
        tmp_wav.unlink(missing_ok=True)


def _crossfade_concat(chunks: List[Tuple[Any, bool]], np: Any, sr: int) -> Tuple[Any, List[Tuple[float, float]]]:
    """Concatenate `(audio_array, is_noise)` chunks with short smooth crossfades.

    Returns `(combined_audio, [(start_sec, end_sec), ...])`.
    """
    if not chunks:
        return np.zeros(0, dtype=np.float32), []

    fade_samples = int(0.025 * sr)
    spans: List[Tuple[float, float]] = []
    out: Optional[Any] = None

    for arr, is_noise in chunks:
        arr = arr.astype(np.float32)
        if out is None:
            spans.append((0.0, len(arr) / sr))
            out = arr
            continue

        ov = min(fade_samples, len(out) // 3, len(arr) // 3) if is_noise else min(int(0.01 * sr), len(out) // 4, len(arr) // 4)
        if ov > 8:
            t = np.linspace(0.0, 1.0, ov, dtype=np.float32)
            blended = out[-ov:] * (1.0 - t) + arr[:ov] * t
            start_idx = len(out) - ov
            out = np.concatenate([out[:-ov], blended, arr[ov:]])
            spans.append((start_idx / sr, len(out) / sr))
        else:
            start_idx = len(out)
            out = np.concatenate([out, arr])
            spans.append((start_idx / sr, len(out) / sr))

    assert out is not None
    return out, spans


def _estimate_word_spans(
    seg_text: str, seg_start: float, seg_end: float, start_word_idx: int
) -> Tuple[List[Dict[str, Any]], int]:
    raw_words = [w for w in seg_text.split() if w.strip()]
    if not raw_words:
        return [], start_word_idx

    dur = max(0.01, seg_end - seg_start)
    weights = []
    for w in raw_words:
        alpha = sum(1 for ch in w if ch.isalnum())
        punct_pause = 2.0 if w[-1:] in ".!?" else (1.0 if w[-1:] in ",;:" else 0.0)
        weights.append(max(1.0, float(alpha) + punct_pause))
    total_w = sum(weights)

    spans: List[Dict[str, Any]] = []
    cur = seg_start
    idx = start_word_idx
    for w, wt in zip(raw_words, weights):
        w_dur = dur * (wt / total_w)
        clean_w = w.strip("\"'([{.,;:!?)]}") or w
        spans.append(
            {
                "i": idx,
                "word": clean_w,
                "start": round(cur, 3),
                "end": round(cur + w_dur, 3),
            }
        )
        cur += w_dur
        idx += 1
    return spans, idx


def _build_atempo_filter(speed: float) -> str:
    filters: List[str] = []
    s = max(0.25, min(4.0, float(speed)))
    while s > 2.0:
        filters.append("atempo=2.0")
        s /= 2.0
    while s < 0.5:
        filters.append("atempo=0.5")
        s /= 0.5
    filters.append(f"atempo={s:.5f}")
    return ",".join(filters)


def _apply_speed_and_export(
    wav_raw: Path,
    wav_final: Path,
    mp3_final: Path,
    speed: float,
    sf: Any,
) -> float:
    if shutil.which("ffmpeg") is None:
        raise RuntimeError("ffmpeg binary is required on PATH to encode WAV/MP3 outputs")

    if abs(speed - 1.0) > 0.01:
        atempo = _build_atempo_filter(speed)
        cmd_wav = [
            "ffmpeg",
            "-y",
            "-v",
            "error",
            "-i",
            str(wav_raw),
            "-filter:a",
            atempo,
            "-ac",
            "1",
            "-ar",
            str(SAMPLE_RATE),
            "-c:a",
            "pcm_s16le",
            str(wav_final),
        ]
        res = subprocess.run(cmd_wav, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        if res.returncode != 0:
            raise RuntimeError(f"ffmpeg atempo failed: {res.stderr.strip()}")
    elif wav_raw != wav_final:
        shutil.copy2(wav_raw, wav_final)

    cmd_mp3 = [
        "ffmpeg",
        "-y",
        "-v",
        "error",
        "-i",
        str(wav_final),
        "-c:a",
        "libmp3lame",
        "-b:a",
        "192k",
        str(mp3_final),
    ]
    res_mp3 = subprocess.run(cmd_mp3, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    if res_mp3.returncode != 0:
        raise RuntimeError(f"ffmpeg mp3 encode failed: {res_mp3.stderr.strip()}")

    info = sf.info(str(wav_final))
    return float(info.duration)


def synthesize_request(req: Dict[str, Any], cache: QwenRuntimeCache) -> Dict[str, Any]:
    t0 = time.monotonic()
    np, sf, torch = _import_runtime()

    text = str(req.get("text") or "").strip()
    if not text:
        raise ValueError("text is empty")

    corpus_name = str(req.get("corpus") or req.get("voice") or "").strip()
    corpus_dir_str = str(req.get("corpus_dir") or "").strip()
    if not corpus_dir_str:
        raise ValueError("corpus_dir is required")
    corpus_dir = Path(corpus_dir_str).expanduser().resolve()
    if not corpus_dir.is_dir():
        raise FileNotFoundError(f"corpus_dir not found: {corpus_dir}")

    options = req.get("options") if isinstance(req.get("options"), dict) else {}
    output_dir_str = str(req.get("output_dir") or "").strip()
    output_dir = (
        Path(output_dir_str).expanduser().resolve()
        if output_dir_str
        else (corpus_dir / "output" / "synth")
    )
    output_dir.mkdir(parents=True, exist_ok=True)

    raw_seed = str(options.get("seed") or "").strip()
    if raw_seed:
        try:
            seed_int = int(raw_seed) & 0xFFFFFFFF
        except ValueError:
            seed_int = abs(hash(raw_seed)) & 0xFFFFFFFF
        seed_str = raw_seed
    else:
        seed_int = random.SystemRandom().randint(1, 2**31 - 1)
        seed_str = str(seed_int)

    torch.manual_seed(seed_int)
    if torch.cuda.is_available():
        torch.cuda.manual_seed_all(seed_int)

    manifest = _load_voice_manifest(corpus_dir)
    model_id = str(manifest.get("base_model") or cache.default_model)
    adapter_path = corpus_dir / "voice" / "adapter.safetensors"
    lora_cfg = _load_adapter_config(corpus_dir, manifest) if adapter_path.is_file() else None

    qwen, has_lora = cache.get_model(
        model_id=model_id,
        adapter_path=adapter_path if adapter_path.is_file() else None,
        lora_cfg_dict=lora_cfg,
    )

    requested_tone = str(options.get("tone") or "auto")
    tone_used, ref_wav, ref_text = _resolve_reference_clip(corpus_dir, manifest, requested_tone)
    prompt_items = cache.get_prompt(qwen, corpus_dir, tone_used, ref_wav, ref_text)

    language = str(options.get("language") or manifest.get("language") or "Auto")
    speed = float(options.get("speed") or 1.0)
    guidance = float(options.get("guidance") or 3.0)
    # Gentle temperature mapping from UI expressiveness/guidance slider (1..5 -> 1.05..0.7).
    default_temp = max(0.65, min(1.05, 1.15 - 0.08 * guidance))
    temperature = float(options.get("temperature") or default_temp)
    top_p = float(options.get("top_p") or 0.95)
    top_k = int(options.get("top_k") or 50)
    repetition_penalty = float(options.get("repetition_penalty") or 1.05)

    segments = _parse_segments(text)
    if not segments:
        raise ValueError("no speakable tokens or pauses found in text")

    chunks: List[Tuple[Any, bool]] = []
    chunk_meta: List[Dict[str, Any]] = []
    sr = SAMPLE_RATE

    for seg in segments:
        kind = seg["kind"]
        if kind == "pause":
            n = max(1, int(round(seg["duration"] * sr)))
            chunks.append((np.zeros(n, dtype=np.float32), False))
            chunk_meta.append(seg)
        elif kind == "noise":
            clip = _extract_noise_clip(corpus_dir, seg["tag"], np, sf)
            if clip is not None:
                chunks.append((clip, True))
            else:
                pause_s = 0.24 if seg["tag"] in {"breath", "sigh"} else 0.18
                chunks.append((np.zeros(int(pause_s * sr), dtype=np.float32), False))
            chunk_meta.append(seg)
        else:
            wavs, out_sr = qwen.generate_voice_clone(
                text=seg["text"],
                language=language,
                voice_clone_prompt=prompt_items,
                do_sample=True,
                temperature=temperature,
                top_p=top_p,
                top_k=top_k,
                repetition_penalty=repetition_penalty,
            )
            sr = int(out_sr)
            wav = np.asarray(wavs[0], dtype=np.float32)
            if wav.ndim > 1:
                wav = wav.mean(axis=-1)
            chunks.append((wav, False))
            chunk_meta.append(seg)

    combined, spans = _crossfade_concat(chunks, np, sr)
    raw_dur = len(combined) / sr if sr > 0 else 0.0

    words: List[Dict[str, Any]] = []
    word_idx = 0
    for meta, (s_t, e_t) in zip(chunk_meta, spans):
        if meta["kind"] == "speech":
            w_spans, word_idx = _estimate_word_spans(meta["text"], s_t, e_t, word_idx)
            words.extend(w_spans)

    stem = f"synth_{int(time.time())}_{uuid.uuid4().hex[:8]}"
    wav_final = output_dir / f"{stem}.wav"
    mp3_final = output_dir / f"{stem}.mp3"

    with tempfile.NamedTemporaryFile(suffix=".wav", delete=False) as tf:
        tmp_raw = Path(tf.name)
    try:
        sf.write(str(tmp_raw), combined, sr, subtype="PCM_16")
        final_dur = _apply_speed_and_export(tmp_raw, wav_final, mp3_final, speed, sf)
    finally:
        tmp_raw.unlink(missing_ok=True)

    if raw_dur > 0.0 and final_dur > 0.0 and abs(final_dur - raw_dur) > 0.01:
        scale = final_dur / raw_dur
        for w in words:
            w["start"] = round(w["start"] * scale, 3)
            w["end"] = round(w["end"] * scale, 3)

    took = round(time.monotonic() - t0, 3)
    mode = "fine-tuned" if has_lora else "zero-shot"

    return {
        "audio_file": str(wav_final),
        "mp3_file": str(mp3_final),
        "duration": round(final_dur, 3),
        "sample_rate": sr,
        "seed": seed_str,
        "mode": mode,
        "backend": "qwen3-tts",
        "words": words,
        "corpus": corpus_name or corpus_dir.name,
        "corpus_name": corpus_name or corpus_dir.name,
        "tone_used": tone_used,
        "took": took,
    }


def run_http_server(bind_addr: str, cache: QwenRuntimeCache) -> int:
    # Fail fast with clear message if dependencies are missing before binding.
    _import_runtime()

    if ":" in bind_addr:
        host, port_s = bind_addr.rsplit(":", 1)
        port = int(port_s)
    else:
        host, port = bind_addr, 8799

    class Handler(BaseHTTPRequestHandler):
        def _send_json(self, code: int, payload: Dict[str, Any]) -> None:
            body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self) -> None:
            if self.path.split("?", 1)[0] == "/health":
                self._send_json(
                    HTTPStatus.OK,
                    {
                        "ok": True,
                        "status": "ok",
                        "backend": "qwen3-tts",
                        "model": cache.default_model,
                        "quantize": cache.quantize,
                        "threads": cache.threads,
                        "loaded_models": cache.loaded_keys(),
                    },
                )
                return
            self._send_json(HTTPStatus.NOT_FOUND, {"error": "not found"})

        def do_POST(self) -> None:
            if self.path.split("?", 1)[0] != "/generate":
                self._send_json(HTTPStatus.NOT_FOUND, {"error": "not found"})
                return
            try:
                length = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(length) if length > 0 else b"{}"
                req = json.loads(raw.decode("utf-8"))
                if not isinstance(req, dict):
                    raise ValueError("JSON body must be an object")
                result = synthesize_request(req, cache)
                self._send_json(HTTPStatus.OK, result)
            except (ValueError, FileNotFoundError) as exc:
                self._send_json(HTTPStatus.BAD_REQUEST, {"error": str(exc)})
            except Exception as exc:
                self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"error": str(exc)})

        def log_message(self, fmt: str, *args: Any) -> None:
            sys.stderr.write(f"[qwen_worker] {self.address_string()} - {fmt % args}\n")

    server = ThreadingHTTPServer((host, port), Handler)
    sys.stderr.write(
        f"[qwen_worker] listening on http://{host}:{port} "
        f"(model={cache.default_model}, quantize={cache.quantize}, threads={cache.threads})\n"
    )
    sys.stderr.flush()
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Qwen3-TTS-12Hz CPU quantized inference worker (stdin JSON or HTTP server)."
    )
    parser.add_argument(
        "--serve",
        metavar="HOST:PORT",
        default="",
        help="Run persistent HTTP server (e.g. 127.0.0.1:8799) instead of stdin/stdout mode",
    )
    parser.add_argument(
        "--quantize",
        choices=["int8", "none"],
        default="int8",
        help="CPU dynamic quantization mode (default: int8)",
    )
    parser.add_argument(
        "--threads",
        type=int,
        default=6,
        help="CPU torch intra-op thread count (default: 6)",
    )
    parser.add_argument(
        "--model",
        default="0.6b",
        help="Default base model if voice.json omits base_model: 0.6b | 1.7b | HF_ID (default: 0.6b)",
    )
    args = parser.parse_args()

    cache = QwenRuntimeCache(
        default_model=args.model,
        quantize=args.quantize,
        threads=args.threads,
    )

    try:
        if args.serve:
            return run_http_server(args.serve, cache)

        raw = sys.stdin.read()
        if not raw.strip():
            raise ValueError("expected JSON request on stdin")
        req = json.loads(raw)
        if not isinstance(req, dict):
            raise ValueError("stdin payload must be a JSON object")
        result = synthesize_request(req, cache)
        sys.stdout.write(json.dumps(result, ensure_ascii=False) + "\n")
        sys.stdout.flush()
        return 0
    except Exception as exc:
        sys.stderr.write(f"error: {exc}\n")
        sys.stderr.flush()
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
