#!/usr/bin/env python3
"""
Mine clean speech utterances from a ytp-machine corpus (`corpus.db`) and
optionally fine-tune a Qwen3-TTS-12Hz (0.6B or 1.7B) Base model with LoRA.

Outputs inside `<corpus>/voice/`:
  - `refs/ref_auto.wav`, `refs/ref_calm.wav`, `refs/ref_lively.wav`, `refs/ref_storytelling.wav`
  - `voice.json` (backend, base_model, model_size, sample_rate, lora_rank, tones, refs)
  - `adapter.safetensors` + `adapter_config.json` (when trained without --mine-only)
"""

from __future__ import annotations

import argparse
import json
import math
import os
import random
import shutil
import sqlite3
import subprocess
import sys
import wave
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple

MODEL_MAP = {
    "0.6b": "Qwen/Qwen3-TTS-12Hz-0.6B-Base",
    "1.7b": "Qwen/Qwen3-TTS-12Hz-1.7B-Base",
}

LORA_TARGET_MODULES = [
    "q_proj",
    "k_proj",
    "v_proj",
    "o_proj",
    "gate_proj",
    "up_proj",
    "down_proj",
]

SAMPLE_RATE = 24000
MAX_GAP_SEC = 0.45
MIN_UTT_SEC = 2.5
MAX_UTT_SEC = 10.0


def resolve_model_id(model_arg: str) -> Tuple[str, str]:
    key = model_arg.strip().lower()
    if key in MODEL_MAP:
        return MODEL_MAP[key], key
    if "0.6b" in key:
        return model_arg.strip(), "0.6b"
    if "1.7b" in key:
        return model_arg.strip(), "1.7b"
    return model_arg.strip(), "custom"


def set_seed(seed: int) -> None:
    random.seed(seed)
    try:
        import numpy as np

        np.random.seed(seed)
    except ImportError:
        pass
    try:
        import torch

        torch.manual_seed(seed)
        if torch.cuda.is_available():
            torch.cuda.manual_seed_all(seed)
    except ImportError:
        pass


@dataclass
class Utterance:
    index: int
    source_id: int
    source_path: Path
    start_time: float
    end_time: float
    text: str
    word_count: int
    avg_movement: Optional[float] = None
    avg_loudness: Optional[float] = None
    avg_pace: Optional[float] = None
    avg_pitch: Optional[float] = None
    wav_path: Optional[Path] = None
    rms: float = 0.0
    peak: float = 0.0

    @property
    def duration(self) -> float:
        return max(0.0, self.end_time - self.start_time)


def _resolve_source_path(corpus_dir: Path, raw_path: str) -> Optional[Path]:
    p = Path(raw_path)
    candidates = [
        p if p.is_absolute() else corpus_dir / p,
        corpus_dir / "downloads" / p.name,
    ]
    for c in candidates:
        if c.is_file():
            return c
    return None


def _table_columns(conn: sqlite3.Connection, table: str) -> set[str]:
    rows = conn.execute(f"PRAGMA table_info({table})").fetchall()
    return {str(r[1]) for r in rows}


def _clean_word_text(words: Sequence[str]) -> str:
    joined = " ".join(w.strip() for w in words if w and w.strip())
    return " ".join(joined.split())


def mine_utterances(corpus_dir: Path, max_utterances: int, seed: int) -> List[Utterance]:
    db_path = corpus_dir / "corpus.db"
    if not db_path.is_file():
        raise FileNotFoundError(f"corpus.db not found in {corpus_dir}")

    conn = sqlite3.connect(str(db_path))
    conn.row_factory = sqlite3.Row
    try:
        tables = {
            str(r[0])
            for r in conn.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()
        }
        if "word_clips" not in tables or "sources" not in tables:
            raise RuntimeError("corpus.db must contain `sources` and `word_clips` tables")

        sources_map: Dict[int, str] = {}
        for row in conn.execute("SELECT id, source_file FROM sources"):
            sources_map[int(row["id"])] = str(row["source_file"])

        has_clip_tone = "clip_tone" in tables
        wc_cols = _table_columns(conn, "word_clips")
        sf_expr = "wc.source_file" if "source_file" in wc_cols else "''"

        if has_clip_tone:
            query = f"""
                SELECT wc.id, wc.source_id, wc.word, wc.start_time, wc.end_time,
                       {sf_expr} AS clip_source_file,
                       ct.movement, ct.loudness, ct.pace, ct.pitch
                FROM word_clips wc
                LEFT JOIN clip_tone ct ON ct.clip_id = wc.id
                ORDER BY wc.source_id ASC, wc.start_time ASC, wc.end_time ASC
            """
        else:
            query = f"""
                SELECT wc.id, wc.source_id, wc.word, wc.start_time, wc.end_time,
                       {sf_expr} AS clip_source_file,
                       NULL AS movement, NULL AS loudness, NULL AS pace, NULL AS pitch
                FROM word_clips wc
                ORDER BY wc.source_id ASC, wc.start_time ASC, wc.end_time ASC
            """

        rows = conn.execute(query).fetchall()
    finally:
        conn.close()

    groups: List[List[sqlite3.Row]] = []
    cur: List[sqlite3.Row] = []
    cur_start = 0.0

    def flush_group() -> None:
        nonlocal cur, cur_start
        if cur:
            groups.append(cur)
        cur = []
        cur_start = 0.0

    for row in rows:
        word = str(row["word"] or "").strip()
        if not word or word.startswith("[") or word.startswith("*"):
            flush_group()
            continue
        st = float(row["start_time"])
        et = float(row["end_time"])
        if et <= st or st < 0.0 or (et - st) > 3.5:
            flush_group()
            continue

        sid = int(row["source_id"])
        if not cur:
            cur = [row]
            cur_start = st
            continue

        prev = cur[-1]
        prev_sid = int(prev["source_id"])
        prev_et = float(prev["end_time"])
        gap = st - prev_et

        if sid != prev_sid or gap >= MAX_GAP_SEC or gap < -0.08:
            flush_group()
            cur = [row]
            cur_start = st
            continue

        if (et - cur_start) > MAX_UTT_SEC:
            flush_group()
            cur = [row]
            cur_start = st
            continue

        cur.append(row)

    flush_group()

    utterances: List[Utterance] = []
    missing_sources = set()

    for g in groups:
        st = float(g[0]["start_time"])
        et = float(g[-1]["end_time"])
        dur = et - st
        if dur < MIN_UTT_SEC or dur > MAX_UTT_SEC or len(g) < 4:
            continue

        sid = int(g[0]["source_id"])
        raw_src = str(g[0]["clip_source_file"] or "") or sources_map.get(sid, "")
        if not raw_src:
            continue
        src_path = _resolve_source_path(corpus_dir, raw_src)
        if src_path is None:
            missing_sources.add(raw_src)
            continue

        text = _clean_word_text([str(r["word"]) for r in g])
        if len(text) < 8:
            continue

        def mean_col(col: str) -> Optional[float]:
            vals = [float(r[col]) for r in g if r[col] is not None]
            return (sum(vals) / len(vals)) if vals else None

        utterances.append(
            Utterance(
                index=len(utterances),
                source_id=sid,
                source_path=src_path,
                start_time=st,
                end_time=et,
                text=text,
                word_count=len(g),
                avg_movement=mean_col("movement"),
                avg_loudness=mean_col("loudness"),
                avg_pace=mean_col("pace"),
                avg_pitch=mean_col("pitch"),
            )
        )

    if not utterances:
        hint = f" (missing source files: {sorted(missing_sources)[:3]})" if missing_sources else ""
        raise RuntimeError(f"No clean 2.5-10s utterances mined from {db_path}{hint}")

    if max_utterances > 0 and len(utterances) > max_utterances:
        # Prefer balanced durations (3.5-8.5s) across sources, deterministically sampled.
        rng = random.Random(seed)
        scored = sorted(
            utterances,
            key=lambda u: abs(u.duration - 5.5) + (0.0 if 3.0 <= u.duration <= 8.5 else 3.0),
        )
        pool = scored[: min(len(scored), max_utterances * 2)]
        rng.shuffle(pool)
        utterances = sorted(pool[:max_utterances], key=lambda u: (u.source_id, u.start_time))

    for i, u in enumerate(utterances):
        u.index = i

    return utterances


def _measure_wav(wav_path: Path) -> Tuple[float, float]:
    with wave.open(str(wav_path), "rb") as wf:
        nframes = wf.getnframes()
        sampwidth = wf.getsampwidth()
        raw = wf.readframes(nframes)
    if nframes == 0 or sampwidth != 2:
        return 0.0, 0.0
    import array

    samples = array.array("h")
    samples.frombytes(raw)
    if not samples:
        return 0.0, 0.0
    step = max(1, len(samples) // 24000)
    sub = samples[::step]
    sq = sum((s / 32768.0) ** 2 for s in sub)
    pk = max(abs(s) / 32768.0 for s in sub)
    rms = math.sqrt(sq / len(sub))
    return rms, pk


def extract_utterance_wavs(utterances: List[Utterance], wav_dir: Path) -> List[Utterance]:
    if shutil.which("ffmpeg") is None:
        raise RuntimeError("ffmpeg binary is required on PATH to extract 24kHz WAV clips")

    wav_dir.mkdir(parents=True, exist_ok=True)
    kept: List[Utterance] = []

    for u in utterances:
        out_wav = wav_dir / f"utt_{u.index:05d}.wav"
        if not out_wav.is_file() or out_wav.stat().st_size < 1024:
            # Pad tiny edges cleanly while preserving transcript boundaries.
            start = max(0.0, u.start_time - 0.04)
            dur = min(MAX_UTT_SEC + 0.1, u.duration + 0.08)
            cmd = [
                "ffmpeg",
                "-y",
                "-v",
                "error",
                "-ss",
                f"{start:.3f}",
                "-t",
                f"{dur:.3f}",
                "-i",
                str(u.source_path),
                "-vn",
                "-ac",
                "1",
                "-ar",
                str(SAMPLE_RATE),
                "-c:a",
                "pcm_s16le",
                str(out_wav),
            ]
            res = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            if res.returncode != 0 or not out_wav.is_file():
                continue

        rms, peak = _measure_wav(out_wav)
        if rms < 0.005:
            # Skip near-silent extractions.
            continue
        u.wav_path = out_wav
        u.rms = rms
        u.peak = peak
        kept.append(u)

    if not kept:
        raise RuntimeError("ffmpeg extracted zero audible utterances from corpus sources")
    return kept


def _zscore_map(values: List[Optional[float]]) -> Dict[int, float]:
    valid = [(i, v) for i, v in enumerate(values) if v is not None]
    if not valid:
        return {}
    mean = sum(v for _, v in valid) / len(valid)
    var = sum((v - mean) ** 2 for _, v in valid) / max(1, len(valid))
    std = math.sqrt(var) or 1.0
    return {i: (v - mean) / std for i, v in valid}


def select_curated_refs(utterances: List[Utterance], refs_dir: Path) -> Tuple[Dict[str, Dict[str, Any]], List[Dict[str, Any]]]:
    refs_dir.mkdir(parents=True, exist_ok=True)

    # Prefer 3.5s - 8.0s clips without severe clipping for voice cloning prompts.
    candidates = [u for u in utterances if 3.0 <= u.duration <= 8.5 and u.peak < 0.99]
    if len(candidates) < 4:
        candidates = list(utterances)

    mov_z = _zscore_map([u.avg_movement for u in candidates])
    loud_z = _zscore_map([u.avg_loudness if u.avg_loudness is not None else u.rms for u in candidates])
    pace_z = _zscore_map([
        u.avg_pace if u.avg_pace is not None else (u.word_count / max(u.duration, 0.1))
        for u in candidates
    ])
    rms_z = _zscore_map([u.rms for u in candidates])

    def pick_best(score_fn, used_indices: set[int]) -> Utterance:
        ordered = sorted(range(len(candidates)), key=score_fn, reverse=True)
        for idx in ordered:
            if candidates[idx].index not in used_indices:
                return candidates[idx]
        return candidates[ordered[0]]

    used: set[int] = set()

    # 1. auto: balanced duration (~5s), near-median energy & pace, clean audio.
    def score_auto(i: int) -> float:
        u = candidates[i]
        dur_pen = abs(u.duration - 5.2) * 0.4
        bal_pen = abs(rms_z.get(i, 0.0)) * 0.5 + abs(pace_z.get(i, 0.0)) * 0.3
        return -dur_pen - bal_pen

    u_auto = pick_best(score_auto, used)
    used.add(u_auto.index)

    # 2. calm: low movement + low loudness/rms + moderate/steady pace.
    def score_calm(i: int) -> float:
        u = candidates[i]
        dur_bonus = 0.3 if 3.5 <= u.duration <= 7.5 else -0.5
        return -mov_z.get(i, 0.0) - loud_z.get(i, rms_z.get(i, 0.0)) - 0.3 * pace_z.get(i, 0.0) + dur_bonus

    u_calm = pick_best(score_calm, used)
    used.add(u_calm.index)

    # 3. lively: high movement + high loudness/rms + energetic pace.
    def score_lively(i: int) -> float:
        u = candidates[i]
        dur_bonus = 0.3 if 3.0 <= u.duration <= 7.5 else -0.4
        return mov_z.get(i, 0.0) + loud_z.get(i, rms_z.get(i, 0.0)) + 0.6 * pace_z.get(i, 0.0) + dur_bonus

    u_lively = pick_best(score_lively, used)
    used.add(u_lively.index)

    # 4. storytelling: longer utterance (4.5-8.5s) with expressive movement and comfortable pace.
    def score_story(i: int) -> float:
        u = candidates[i]
        dur_score = min(u.duration, 8.0) * 0.35
        return dur_score + 0.7 * mov_z.get(i, 0.0) - 0.3 * abs(pace_z.get(i, 0.0))

    u_story = pick_best(score_story, used)

    picks = [
        ("auto", "auto (natural)", u_auto),
        ("calm", "calm", u_calm),
        ("lively", "lively", u_lively),
        ("storytelling", "storytelling", u_story),
    ]

    refs_meta: Dict[str, Dict[str, Any]] = {}
    tones_meta: List[Dict[str, Any]] = []

    for tone_id, label, utt in picks:
        assert utt.wav_path is not None
        dst_name = f"ref_{tone_id}.wav"
        dst_path = refs_dir / dst_name
        shutil.copy2(utt.wav_path, dst_path)
        rel = f"refs/{dst_name}"
        refs_meta[tone_id] = {
            "audio": rel,
            "text": utt.text,
            "duration": round(utt.duration, 3),
            "source_id": utt.source_id,
        }
        tones_meta.append(
            {
                "id": tone_id,
                "label": label,
                "ref_audio": rel,
                "ref_text": utt.text,
            }
        )

    return refs_meta, tones_meta


def load_existing_refs(
    voice_dir: Path,
    refs_dir: Path,
) -> Optional[Tuple[Dict[str, Dict[str, Any]], List[Dict[str, Any]]]]:
    auto_wav = refs_dir / "ref_auto.wav"
    if not auto_wav.is_file():
        return None

    manifest_path = voice_dir / "voice.json"
    if manifest_path.is_file():
        try:
            data = json.loads(manifest_path.read_text(encoding="utf-8"))
            refs = data.get("refs")
            tones = data.get("tones")
            if isinstance(refs, dict) and isinstance(refs.get("auto"), dict) and isinstance(tones, list) and tones:
                return refs, tones
        except Exception:
            pass

    default_labels = {
        "auto": "auto (natural)",
        "calm": "calm",
        "lively": "lively",
        "storytelling": "storytelling",
    }
    refs_meta: Dict[str, Dict[str, Any]] = {}
    tones_meta: List[Dict[str, Any]] = []
    seen: set[str] = set()
    ordered_paths = [refs_dir / f"ref_{k}.wav" for k in default_labels] + sorted(refs_dir.glob("ref_*.wav"))
    for wav_path in ordered_paths:
        if not wav_path.is_file():
            continue
        tone_id = wav_path.stem[len("ref_") :]
        if not tone_id or tone_id in seen:
            continue
        seen.add(tone_id)
        dur = 0.0
        try:
            with wave.open(str(wav_path), "rb") as wf:
                sr = wf.getframerate()
                if sr > 0:
                    dur = round(wf.getnframes() / float(sr), 3)
        except Exception:
            pass
        rel = f"refs/{wav_path.name}"
        refs_meta[tone_id] = {
            "audio": rel,
            "text": "",
            "duration": dur,
        }
        tones_meta.append(
            {
                "id": tone_id,
                "label": default_labels.get(tone_id, tone_id),
                "ref_audio": rel,
                "ref_text": "",
            }
        )

    return (refs_meta, tones_meta) if "auto" in refs_meta else None


def write_voice_manifest(
    voice_dir: Path,
    model_id: str,
    model_size: str,
    utterances: List[Utterance],
    tones_meta: List[Dict[str, Any]],
    refs_meta: Dict[str, Dict[str, Any]],
    trained: bool,
    lora_rank: Optional[int] = None,
    lora_alpha: Optional[int] = None,
    epochs: int = 0,
    merged_model: bool = False,
) -> Path:
    total_hours = sum(u.duration for u in utterances) / 3600.0
    manifest: Dict[str, Any] = {
        "backend": "qwen3-tts",
        "base_model": model_id,
        "model_size": model_size,
        "sample_rate": SAMPLE_RATE,
        "trained": trained,
        "mode": "fine-tuned" if trained else "zero-shot",
        "utterances": len(utterances),
        "hours": round(total_hours, 4),
        "tones": tones_meta,
        "refs": refs_meta,
    }
    if trained and lora_rank is not None:
        manifest["lora_rank"] = lora_rank
        manifest["rank"] = lora_rank
        manifest["lora_alpha"] = lora_alpha
        manifest["epochs"] = epochs
        manifest["lora_config"] = {
            "r": lora_rank,
            "lora_alpha": lora_alpha,
            "lora_dropout": 0.05,
            "bias": "none",
            "target_modules": list(LORA_TARGET_MODULES),
        }
        if merged_model:
            manifest["merged_model"] = "model"

    out = voice_dir / "voice.json"
    out.write_text(json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    return out


def _encode_audio_codes(qwen3tts: Any, utterances: List[Utterance], device_str: str) -> List[List[List[int]]]:
    import soundfile as sf

    speech_tok = getattr(qwen3tts.model, "speech_tokenizer", None)
    if speech_tok is None:
        from qwen_tts import Qwen3TTSTokenizer

        speech_tok = Qwen3TTSTokenizer.from_pretrained(
            "Qwen/Qwen3-TTS-Tokenizer-12Hz",
            device_map=device_str,
        )

    all_codes: List[List[List[int]]] = []
    batch_size = 16
    for i in range(0, len(utterances), batch_size):
        chunk = utterances[i : i + batch_size]
        wavs = []
        for u in chunk:
            assert u.wav_path is not None
            wav, sr = sf.read(str(u.wav_path), dtype="float32", always_2d=False)
            if wav.ndim > 1:
                wav = wav.mean(axis=-1)
            wavs.append(wav)
        enc = speech_tok.encode(wavs, sr=SAMPLE_RATE)
        for code in enc.audio_codes:
            all_codes.append(code.detach().cpu().tolist())
    return all_codes


def train_lora(
    corpus_dir: Path,
    voice_dir: Path,
    utterances: List[Utterance],
    refs_meta: Dict[str, Dict[str, Any]],
    tones_meta: List[Dict[str, Any]],
    model_id: str,
    model_size: str,
    epochs: int,
    rank: int,
    alpha: int,
    lr: float,
    batch_size: int,
    grad_accum: int,
    device_pref: str,
    seed: int,
    merge_model: bool = True,
) -> None:
    try:
        import numpy as np
        import soundfile as sf
        import torch
        from accelerate import Accelerator
        from peft import LoraConfig, get_peft_model
        from qwen_tts import Qwen3TTSModel
        from qwen_tts.core.models.modeling_qwen3_tts import mel_spectrogram
        from safetensors.torch import load_file, save_file
        from torch.optim import AdamW
        from torch.utils.data import DataLoader, Dataset
    except ImportError as exc:
        raise RuntimeError(
            f"Missing GPU training dependency ({exc}). Install with:\n"
            "  pip install -r tools/synth/requirements-train.txt"
        ) from exc

    if device_pref == "auto":
        use_cuda = torch.cuda.is_available()
        device_str = "cuda:0" if use_cuda else "cpu"
    elif device_pref == "cuda":
        if not torch.cuda.is_available():
            raise RuntimeError("--device cuda requested, but torch.cuda.is_available() is False")
        use_cuda = True
        device_str = "cuda:0"
    else:
        use_cuda = False
        device_str = "cpu"

    if use_cuda and torch.cuda.is_bf16_supported():
        dtype = torch.bfloat16
        mixed_precision = "bf16"
    elif use_cuda:
        dtype = torch.float16
        mixed_precision = "fp16"
    else:
        dtype = torch.float32
        mixed_precision = "no"

    print(f"[train] loading {model_id} on {device_str} (dtype={dtype})", flush=True)
    load_kwargs: Dict[str, Any] = {"dtype": dtype}
    if use_cuda:
        load_kwargs["device_map"] = device_str
        try:
            import flash_attn  # noqa: F401

            load_kwargs["attn_implementation"] = "flash_attention_2"
        except ImportError:
            load_kwargs["attn_implementation"] = "sdpa"

    qwen3tts = Qwen3TTSModel.from_pretrained(model_id, **load_kwargs)
    config = qwen3tts.model.config
    processor = qwen3tts.processor

    # Encode 12Hz discrete audio codes for all mined utterances.
    print(f"[train] encoding {len(utterances)} utterances with 12Hz speech tokenizer...", flush=True)
    audio_codes_list = _encode_audio_codes(qwen3tts, utterances, device_str)

    # Use curated auto ref clip as consistent speaker reference mel.
    ref_wav_path = voice_dir / refs_meta["auto"]["audio"]

    class QwenLoRADataset(Dataset):
        def __init__(self, items: List[Tuple[Utterance, List[List[int]]]]) -> None:
            self.items = items
            ref_wav, sr = sf.read(str(ref_wav_path), dtype="float32", always_2d=False)
            if ref_wav.ndim > 1:
                ref_wav = ref_wav.mean(axis=-1)
            assert sr == SAMPLE_RATE, f"Expected {SAMPLE_RATE}Hz ref wav, got {sr}"
            with torch.inference_mode():
                self.ref_mel = mel_spectrogram(
                    torch.from_numpy(ref_wav.astype(np.float32)).unsqueeze(0),
                    n_fft=1024,
                    num_mels=128,
                    sampling_rate=SAMPLE_RATE,
                    hop_size=256,
                    win_size=1024,
                    fmin=0,
                    fmax=12000,
                ).transpose(1, 2)

        def __len__(self) -> int:
            return len(self.items)

        def __getitem__(self, idx: int) -> Dict[str, Any]:
            utt, codes = self.items[idx]
            prompt = f"<|im_start|>assistant\n{utt.text}<|im_end|>\n<|im_start|>assistant\n"
            tok = processor(text=prompt, return_tensors="pt", padding=True)
            text_ids = tok["input_ids"]
            if text_ids.dim() == 1:
                text_ids = text_ids.unsqueeze(0)
            return {
                "text_ids": text_ids[:, :-5],
                "audio_codes": torch.tensor(codes, dtype=torch.long),
                "ref_mel": self.ref_mel,
            }

        def collate_fn(self, batch: List[Dict[str, Any]]) -> Dict[str, torch.Tensor]:
            lengths = [b["text_ids"].shape[1] + b["audio_codes"].shape[0] for b in batch]
            max_len = max(lengths) + 8
            bsz = len(batch)

            input_ids = torch.zeros((bsz, max_len, 2), dtype=torch.long)
            codec_ids = torch.zeros((bsz, max_len, 16), dtype=torch.long)
            text_mask = torch.zeros((bsz, max_len), dtype=torch.bool)
            codec_mask_emb = torch.zeros((bsz, max_len), dtype=torch.bool)
            codec_mask = torch.zeros((bsz, max_len), dtype=torch.bool)
            attention_mask = torch.zeros((bsz, max_len), dtype=torch.long)
            codec_0_labels = torch.full((bsz, max_len), -100, dtype=torch.long)

            tc = config.talker_config
            for i, data in enumerate(batch):
                t_ids = data["text_ids"]
                a_codes = data["audio_codes"]
                a_c0 = a_codes[:, 0]
                t_len = t_ids.shape[1]
                c_len = a_c0.shape[0]

                input_ids[i, :3, 0] = t_ids[0, :3]
                input_ids[i, 3:7, 0] = config.tts_pad_token_id
                input_ids[i, 7, 0] = config.tts_bos_token_id
                input_ids[i, 8 : 8 + t_len - 3, 0] = t_ids[0, 3:]
                input_ids[i, 8 + t_len - 3, 0] = config.tts_eos_token_id
                input_ids[i, 8 + t_len - 2 : 8 + t_len + c_len, 0] = config.tts_pad_token_id
                text_mask[i, : 8 + t_len + c_len] = True

                input_ids[i, 3:8, 1] = torch.tensor(
                    [
                        tc.codec_nothink_id,
                        tc.codec_think_bos_id,
                        tc.codec_think_eos_id,
                        0,
                        tc.codec_pad_id,
                    ],
                    dtype=torch.long,
                )
                input_ids[i, 8 : 8 + t_len - 2, 1] = tc.codec_pad_id
                input_ids[i, 8 + t_len - 2, 1] = tc.codec_bos_id
                input_ids[i, 8 + t_len - 1 : 8 + t_len - 1 + c_len, 1] = a_c0
                input_ids[i, 8 + t_len - 1 + c_len, 1] = tc.codec_eos_token_id

                codec_0_labels[i, 8 + t_len - 1 : 8 + t_len - 1 + c_len] = a_c0
                codec_0_labels[i, 8 + t_len - 1 + c_len] = tc.codec_eos_token_id

                codec_ids[i, 8 + t_len - 1 : 8 + t_len - 1 + c_len, :] = a_codes

                codec_mask_emb[i, 3 : 8 + t_len + c_len] = True
                codec_mask_emb[i, 6] = False

                codec_mask[i, 8 + t_len - 1 : 8 + t_len - 1 + c_len] = True
                attention_mask[i, : 8 + t_len + c_len] = 1

            ref_mels = torch.cat([b["ref_mel"] for b in batch], dim=0)
            return {
                "input_ids": input_ids,
                "ref_mels": ref_mels,
                "attention_mask": attention_mask,
                "text_embedding_mask": text_mask.unsqueeze(-1),
                "codec_embedding_mask": codec_mask_emb.unsqueeze(-1),
                "codec_0_labels": codec_0_labels,
                "codec_ids": codec_ids,
                "codec_mask": codec_mask,
            }

    dataset = QwenLoRADataset(list(zip(utterances, audio_codes_list)))
    dataloader = DataLoader(
        dataset,
        batch_size=batch_size,
        shuffle=True,
        collate_fn=dataset.collate_fn,
    )

    # Freeze non-talker components and attach LoRA to talker transformer & code_predictor.
    for p in qwen3tts.model.parameters():
        p.requires_grad = False

    lora_cfg = LoraConfig(
        r=rank,
        lora_alpha=alpha,
        lora_dropout=0.05,
        bias="none",
        target_modules=LORA_TARGET_MODULES,
    )
    peft_talker = get_peft_model(qwen3tts.model.talker, lora_cfg)
    if hasattr(peft_talker, "enable_input_require_grads"):
        peft_talker.enable_input_require_grads()
    if hasattr(peft_talker, "gradient_checkpointing_enable"):
        peft_talker.gradient_checkpointing_enable()
    peft_talker.print_trainable_parameters()

    # Offload speech_tokenizer to CPU now that all 12Hz codes are pre-encoded.
    st = getattr(qwen3tts.model, "speech_tokenizer", None)
    if st is not None:
        if hasattr(st, "to"):
            st.to("cpu")
        elif hasattr(st, "model") and hasattr(st.model, "to"):
            st.model.to("cpu")
    if torch.cuda.is_available():
        torch.cuda.empty_cache()

    speaker_encoder = qwen3tts.model.speaker_encoder
    speaker_encoder.eval()

    trainable_params = [p for p in peft_talker.parameters() if p.requires_grad]
    optimizer = AdamW(trainable_params, lr=lr, weight_decay=0.01)

    steps_per_epoch = max(1, math.ceil(len(dataloader) / max(1, grad_accum)))
    total_optim_steps = max(1, steps_per_epoch * max(1, epochs))
    warmup_steps = max(1, int(round(total_optim_steps * 0.05))) if total_optim_steps > 1 else 0

    def lr_lambda(current_step: int) -> float:
        if warmup_steps > 0 and current_step < warmup_steps:
            return float(current_step + 1) / float(warmup_steps)
        decay_steps = max(1, total_optim_steps - warmup_steps)
        progress = min(1.0, float(current_step - warmup_steps) / float(decay_steps))
        cosine = 0.5 * (1.0 + math.cos(math.pi * progress))
        return 0.1 + 0.9 * cosine

    scheduler = torch.optim.lr_scheduler.LambdaLR(optimizer, lr_lambda)

    accelerator = Accelerator(
        gradient_accumulation_steps=grad_accum,
        mixed_precision=mixed_precision,
    )
    peft_talker, optimizer, dataloader = accelerator.prepare(peft_talker, optimizer, dataloader)
    speaker_encoder = speaker_encoder.to(accelerator.device, dtype=dtype)

    peft_talker.train()
    for epoch in range(epochs):
        epoch_loss = 0.0
        steps = 0
        for step, batch in enumerate(dataloader):
            with accelerator.accumulate(peft_talker):
                with accelerator.autocast():
                    input_ids = batch["input_ids"]
                    codec_ids = batch["codec_ids"]
                    ref_mels = batch["ref_mels"].to(accelerator.device, dtype=dtype)
                    text_emb_mask = batch["text_embedding_mask"].to(dtype=dtype)
                    codec_emb_mask = batch["codec_embedding_mask"].to(dtype=dtype)
                    attention_mask = batch["attention_mask"]
                    codec_0_labels = batch["codec_0_labels"]
                    codec_mask = batch["codec_mask"]

                    with torch.no_grad():
                        spk_emb = speaker_encoder(ref_mels).detach().to(dtype=dtype)

                    unwrapped = accelerator.unwrap_model(peft_talker)
                    base_talker = unwrapped.get_base_model()

                    in_text_ids = input_ids[:, :, 0]
                    in_codec_ids = input_ids[:, :, 1]

                    text_emb = (
                        base_talker.text_projection(base_talker.model.text_embedding(in_text_ids))
                        * text_emb_mask
                    )
                    codec_emb = base_talker.model.codec_embedding(in_codec_ids) * codec_emb_mask
                    codec_emb[:, 6, :] = spk_emb
                    input_embeddings = (text_emb + codec_emb).to(dtype=dtype)

                    for code_i in range(1, 16):
                        c_emb = base_talker.code_predictor.get_input_embeddings()[code_i - 1](
                            codec_ids[:, :, code_i]
                        )
                        input_embeddings = input_embeddings + c_emb.to(dtype=dtype) * codec_mask.unsqueeze(-1).to(dtype=dtype)

                    outputs = peft_talker(
                        inputs_embeds=input_embeddings[:, :-1, :].to(dtype=dtype),
                        attention_mask=attention_mask[:, :-1],
                        labels=codec_0_labels[:, 1:],
                        output_hidden_states=True,
                    )

                    hs = outputs.hidden_states
                    hidden_states = hs[0][-1] if isinstance(hs[0], (tuple, list)) else hs[-1]
                    talker_hidden = hidden_states[codec_mask[:, :-1]]
                    talker_codes = codec_ids[codec_mask]

                    _, sub_loss = base_talker.forward_sub_talker_finetune(talker_codes, talker_hidden)
                    loss = outputs.loss + 0.3 * sub_loss

                accelerator.backward(loss)
                if accelerator.sync_gradients:
                    accelerator.clip_grad_norm_(trainable_params, 1.0)
                optimizer.step()
                if accelerator.sync_gradients:
                    scheduler.step()
                optimizer.zero_grad()

                epoch_loss += float(loss.detach().item())
                steps += 1

            if step % 10 == 0:
                cur_lr = scheduler.get_last_lr()[0]
                accelerator.print(
                    f"[train] epoch {epoch + 1}/{epochs} step {step}/{len(dataloader)} loss={loss.item():.4f} lr={cur_lr:.2e}"
                )

        avg = epoch_loss / max(1, steps)
        accelerator.print(f"[train] epoch {epoch + 1}/{epochs} mean_loss={avg:.4f}")

    accelerator.wait_for_everyone()
    if accelerator.is_main_process:
        unwrapped = accelerator.unwrap_model(peft_talker)
        tmp_save = corpus_dir / ".voice_train" / "peft_out"
        if tmp_save.exists():
            shutil.rmtree(tmp_save)
        tmp_save.mkdir(parents=True, exist_ok=True)
        unwrapped.save_pretrained(str(tmp_save))

        # Normalize PEFT weights to `<corpus>/voice/adapter.safetensors` + `adapter_config.json`.
        src_st = tmp_save / "adapter_model.safetensors"
        dst_st = voice_dir / "adapter.safetensors"
        if src_st.is_file():
            shutil.copy2(src_st, dst_st)
        else:
            from peft import get_peft_model_state_dict

            sd = {k: v.detach().cpu() for k, v in get_peft_model_state_dict(unwrapped).items()}
            save_file(sd, str(dst_st))

        src_cfg = tmp_save / "adapter_config.json"
        dst_cfg = voice_dir / "adapter_config.json"
        if src_cfg.is_file():
            shutil.copy2(src_cfg, dst_cfg)

        manifest_path = write_voice_manifest(
            voice_dir=voice_dir,
            model_id=model_id,
            model_size=model_size,
            utterances=utterances,
            tones_meta=tones_meta,
            refs_meta=refs_meta,
            trained=True,
            lora_rank=rank,
            lora_alpha=alpha,
            epochs=epochs,
            merged_model=merge_model,
        )
        size_mb = dst_st.stat().st_size / (1024 * 1024)
        print(f"[train] saved LoRA adapter: {dst_st} ({size_mb:.2f} MiB)")
        print(f"[train] saved manifest: {manifest_path}")

        if merge_model:
            model_out = voice_dir / "model"
            if model_out.exists():
                shutil.rmtree(model_out)
            model_out.mkdir(parents=True, exist_ok=True)

            # Copy all non-model.safetensors files/dirs (config.json, speech_tokenizer/, tokenizer files).
            snapshot_dir: Optional[Path] = None
            local_candidate = Path(model_id)
            if local_candidate.is_dir():
                snapshot_dir = local_candidate
            else:
                from huggingface_hub import snapshot_download

                snapshot_dir = Path(snapshot_download(model_id, local_files_only=True))

            if not snapshot_dir.is_dir():
                raise RuntimeError(f"Base model snapshot directory not found for {model_id}")

            skip_suffixes = (".safetensors", ".bin", ".pt", ".pth", ".index.json")
            for entry in snapshot_dir.iterdir():
                if entry.name.startswith("."):
                    continue
                dst_entry = model_out / entry.name
                if entry.is_dir():
                    shutil.copytree(entry, dst_entry, dirs_exist_ok=True)
                elif entry.is_file() and not entry.name.endswith(skip_suffixes):
                    shutil.copy2(entry, dst_entry)

            print("[train] merging LoRA weights into base model on CPU...", flush=True)
            base_st_path = snapshot_dir / "model.safetensors"
            if base_st_path.is_file():
                base_sd = load_file(str(base_st_path), device="cpu")
            elif (snapshot_dir / "model.safetensors.index.json").is_file():
                idx = json.loads((snapshot_dir / "model.safetensors.index.json").read_text(encoding="utf-8"))
                base_sd = {}
                for shard_name in sorted(set(idx.get("weight_map", {}).values())):
                    base_sd.update(load_file(str(snapshot_dir / shard_name), device="cpu"))
            else:
                raise FileNotFoundError(f"model.safetensors not found in {snapshot_dir}")

            adapter_sd = load_file(str(dst_st), device="cpu")
            scale = float(alpha) / float(rank)
            merged_tensors = 0
            for key, a_tensor in adapter_sd.items():
                if ".lora_A." not in key:
                    continue
                prefix, suffix = key.split(".lora_A.", 1)
                b_key = f"{prefix}.lora_B.{suffix}"
                if b_key not in adapter_sd:
                    raise KeyError(f"Missing LoRA B tensor {b_key} for {key}")
                b_tensor = adapter_sd[b_key]

                clean = prefix
                if clean.startswith("base_model.model."):
                    clean = clean[len("base_model.model.") :]

                target_key = None
                for cand in (f"talker.{clean}.weight", f"{clean}.weight"):
                    if cand in base_sd:
                        target_key = cand
                        break
                if target_key is None:
                    raise KeyError(f"Cannot match LoRA key {key} (clean={clean}) in base model state dict")

                w = base_sd[target_key]
                base_sd[target_key] = (w.float() + (b_tensor.float() @ a_tensor.float()) * scale).to(w.dtype)
                merged_tensors += 1

            save_file(base_sd, str(model_out / "model.safetensors"))
            print(
                f"[train] saved merged standalone model ({merged_tensors} LoRA tensors): {model_out}",
                flush=True,
            )


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Mine utterances from corpus.db and train a Qwen3-TTS-12Hz LoRA voice."
    )
    parser.add_argument("--corpus", required=True, help="Path to corpus directory (containing corpus.db)")
    parser.add_argument(
        "--model",
        default="0.6b",
        help="Model size or HF repo id: 0.6b | 1.7b | HF_ID (default: 0.6b)",
    )
    parser.add_argument("--epochs", type=int, default=10, help="Training epochs (default: 10)")
    parser.add_argument("--rank", type=int, default=16, help="LoRA rank r (default: 16)")
    parser.add_argument("--alpha", type=int, default=32, help="LoRA alpha (default: 32)")
    parser.add_argument("--lr", type=float, default=1e-4, help="Learning rate (default: 1e-4)")
    parser.add_argument("--batch-size", type=int, default=4, help="Per-step batch size (default: 4)")
    parser.add_argument("--grad-accum", type=int, default=4, help="Gradient accumulation steps (default: 4)")
    parser.add_argument(
        "--max-utterances",
        type=int,
        default=400,
        help="Max mined utterances (0 = unlimited; default: 400)",
    )
    parser.add_argument("--device", choices=["auto", "cuda", "cpu"], default="auto", help="Training device")
    parser.add_argument(
        "--mine-only",
        action="store_true",
        help="Only extract curated voice/refs/*.wav + voice.json for instant zero-shot cloning",
    )
    parser.add_argument(
        "--keep-refs",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="Keep existing voice/refs/*.wav and refs/tones in voice.json when ref_auto.wav exists (default: enabled; pass --no-keep-refs to overwrite)",
    )
    parser.add_argument(
        "--merge-model",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="Merge LoRA weights and export standalone model into <corpus>/voice/model/ for native Rust Candle (default: enabled; pass --no-merge-model to skip)",
    )
    parser.add_argument("--seed", type=int, default=42, help="Random seed (default: 42)")
    args = parser.parse_args()

    set_seed(args.seed)
    corpus_dir = Path(args.corpus).expanduser().resolve()
    if not corpus_dir.is_dir():
        print(f"error: corpus directory does not exist: {corpus_dir}", file=sys.stderr)
        return 1

    model_id, model_size = resolve_model_id(args.model)
    voice_dir = corpus_dir / "voice"
    refs_dir = voice_dir / "refs"
    work_wavs_dir = corpus_dir / ".voice_train" / "wavs"

    try:
        print(f"[mine] scanning {corpus_dir / 'corpus.db'} ...", flush=True)
        utterances = mine_utterances(corpus_dir, max_utterances=args.max_utterances, seed=args.seed)
        print(f"[mine] candidate utterances: {len(utterances)}; extracting 24kHz mono WAVs...", flush=True)
        utterances = extract_utterance_wavs(utterances, work_wavs_dir)
        print(f"[mine] extracted {len(utterances)} clean WAVs", flush=True)

        existing_refs = load_existing_refs(voice_dir, refs_dir) if args.keep_refs else None
        if existing_refs is not None:
            refs_meta, tones_meta = existing_refs
            print(f"[mine] keeping existing refs in {refs_dir}: {', '.join(refs_meta.keys())}", flush=True)
        else:
            refs_meta, tones_meta = select_curated_refs(utterances, refs_dir)
            print(f"[mine] curated refs written to {refs_dir}: {', '.join(refs_meta.keys())}", flush=True)

        if args.mine_only:
            manifest_path = write_voice_manifest(
                voice_dir=voice_dir,
                model_id=model_id,
                model_size=model_size,
                utterances=utterances,
                tones_meta=tones_meta,
                refs_meta=refs_meta,
                trained=False,
            )
            print(f"[mine-only] wrote zero-shot manifest: {manifest_path}", flush=True)
            return 0

        train_lora(
            corpus_dir=corpus_dir,
            voice_dir=voice_dir,
            utterances=utterances,
            refs_meta=refs_meta,
            tones_meta=tones_meta,
            model_id=model_id,
            model_size=model_size,
            epochs=args.epochs,
            rank=args.rank,
            alpha=args.alpha,
            lr=args.lr,
            batch_size=args.batch_size,
            grad_accum=args.grad_accum,
            device_pref=args.device,
            seed=args.seed,
            merge_model=args.merge_model,
        )
        return 0
    except Exception as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
