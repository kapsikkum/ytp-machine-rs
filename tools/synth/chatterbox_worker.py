#!/usr/bin/env python3
"""
Chatterbox TTS inference worker (ROCm/CUDA GPU auto-detected, CPU fallback) for ytp-machine.

Supports two modes matching tools/synth/qwen_worker.py:
  1. One-shot stdin -> stdout JSON mode (default, for YTP_SYNTH_CMD):
       echo '{"text":"hello","corpus_dir":"/path/to/corpus"}' | ./chatterbox_worker.py
  2. Persistent HTTP server mode (--serve 127.0.0.1:8799):
       ./chatterbox_worker.py --serve 127.0.0.1:8799 --variant standard --device auto --threads 6
     Exposes GET /health and POST /generate with hot model + cached reference conditionals.
"""

from __future__ import annotations

import argparse
import inspect
import json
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

SAMPLE_RATE = 24000
TAG_RE = re.compile(r"(\[[A-Za-z0-9_.\-= ]+\]|\*[A-Za-z0-9_ ]+\*)")
WORD_ANNOT_RE = re.compile(r"(\^(?:[+-]?\d+|[A-Ga-g][#b]?\d))?(?:\{[^}]*\})?")
PAUSE_NAMES = {"pause", "break", "sil", "silence"}
CHATTERBOX_NATIVE_TAGS = {
    "laugh",
    "chuckle",
    "sigh",
    "cough",
    "gasp",
    "groan",
    "sniff",
    "shush",
    "clear throat",
}


def _import_runtime():
    missing: List[str] = []
    for mod, pkg in [
        ("numpy", "numpy"),
        ("soundfile", "soundfile"),
        ("torch", "torch"),
        ("chatterbox", "chatterbox-tts"),
    ]:
        try:
            __import__(mod)
        except ImportError:
            missing.append(pkg)
    if missing:
        raise RuntimeError(
            "Missing Chatterbox TTS inference dependencies: "
            + ", ".join(missing)
            + ". Install with:\n"
            + "  pip install chatterbox-tts numpy soundfile"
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


def _resolve_device(torch: Any, device_arg: str) -> str:
    req = (device_arg or "auto").strip().lower()
    if req == "auto":
        return "cuda" if torch.cuda.is_available() else "cpu"
    if req == "cuda":
        if not torch.cuda.is_available():
            raise RuntimeError("Requested --device cuda but torch.cuda.is_available() is False")
        return "cuda"
    if req == "cpu":
        return "cpu"
    raise ValueError(f"Unsupported --device value: {device_arg}")


def _load_chatterbox_class(variant: str) -> Any:
    if variant == "turbo":
        try:
            from chatterbox.tts_turbo import ChatterboxTurboTTS

            return ChatterboxTurboTTS
        except ImportError:
            pass
        try:
            from chatterbox import tts as chatterbox_tts

            cls = getattr(chatterbox_tts, "ChatterboxTurboTTS", None)
            if cls is not None:
                return cls
        except ImportError:
            pass
        raise RuntimeError(
            "ChatterboxTurboTTS is not available in the installed chatterbox-tts package; "
            "upgrade chatterbox-tts or use --variant standard"
        )

    from chatterbox.tts import ChatterboxTTS

    return ChatterboxTTS


class ChatterboxRuntimeCache:
    """Thread-safe cache for hot Chatterbox models and prepared reference conditionals."""

    def __init__(self, variant: str, device: str, threads: int) -> None:
        self.variant = variant
        self.device_arg = device
        self.threads = threads
        self._lock = threading.RLock()
        self._infer_lock = threading.Lock()
        self._models: Dict[Tuple[str, str], Any] = {}
        self._conds: Dict[Tuple[str, str, str, float, Optional[float]], Any] = {}
        self._resolved_device: Optional[str] = None
        self._tuned = False

    @property
    def device(self) -> str:
        return self._resolved_device or self.device_arg

    def loaded_keys(self) -> List[str]:
        with self._lock:
            return [f"{variant}@{dev}" for (variant, dev) in self._models]

    def get_model(self) -> Tuple[Any, str]:
        _, _, torch = _import_runtime()
        with self._lock:
            dev = _resolve_device(torch, self.device_arg)
            self._resolved_device = dev
            if dev == "cpu" and not self._tuned:
                _apply_cpu_tuning(torch, self.threads)
                self._tuned = True

            key = (self.variant, dev)
            if key in self._models:
                return self._models[key], dev

            cls = _load_chatterbox_class(self.variant)
            model = cls.from_pretrained(device=dev)
            if hasattr(model, "eval") and callable(model.eval):
                model.eval()
            self._models[key] = model
            return model, dev

    def synthesize_segment(
        self,
        text: str,
        ref_wav: Path,
        cfg_weight: float,
        exaggeration: float,
        options: Dict[str, Any],
    ) -> Tuple[Any, int]:
        np, _, torch = _import_runtime()
        model, dev = self.get_model()

        mtime = ref_wav.stat().st_mtime
        has_prepare = hasattr(model, "prepare_conditionals") and callable(model.prepare_conditionals)
        prep_params = inspect.signature(model.prepare_conditionals).parameters if has_prepare else {}
        supports_prep_exag = "exaggeration" in prep_params
        exag_key = round(exaggeration, 4) if supports_prep_exag else None
        cond_key = (self.variant, dev, str(ref_wav), mtime, exag_key)

        gen_params = inspect.signature(model.generate).parameters

        with self._infer_lock:
            conds_prepared = False
            if has_prepare:
                cached = self._conds.get(cond_key)
                if cached is not None and hasattr(model, "conds"):
                    model.conds = cached
                    conds_prepared = True
                else:
                    if supports_prep_exag:
                        model.prepare_conditionals(str(ref_wav), exaggeration=exaggeration)
                    else:
                        model.prepare_conditionals(str(ref_wav))
                    if hasattr(model, "conds") and model.conds is not None:
                        self._conds[cond_key] = model.conds
                        conds_prepared = True

            gen_kwargs: Dict[str, Any] = {}
            if "audio_prompt_path" in gen_params:
                gen_kwargs["audio_prompt_path"] = None if conds_prepared else str(ref_wav)
            if "cfg_weight" in gen_params:
                gen_kwargs["cfg_weight"] = cfg_weight
            if "exaggeration" in gen_params:
                gen_kwargs["exaggeration"] = exaggeration

            for opt_name, cast in [
                ("temperature", float),
                ("top_p", float),
                ("top_k", int),
                ("repetition_penalty", float),
            ]:
                if opt_name in gen_params and options.get(opt_name) not in (None, ""):
                    gen_kwargs[opt_name] = cast(options[opt_name])

            with torch.inference_mode():
                wav_out = model.generate(text, **gen_kwargs)

        if isinstance(wav_out, (tuple, list)):
            wav_out = wav_out[0]
        if hasattr(wav_out, "detach"):
            wav_arr = wav_out.detach().cpu().numpy()
        else:
            wav_arr = np.asarray(wav_out)
        wav_arr = np.asarray(wav_arr, dtype=np.float32)
        if wav_arr.ndim > 1:
            wav_arr = wav_arr.squeeze()
        if wav_arr.ndim > 1:
            wav_arr = wav_arr.mean(axis=0 if wav_arr.shape[0] <= 8 else -1)

        sr = int(getattr(model, "sr", SAMPLE_RATE) or SAMPLE_RATE)
        return wav_arr.astype(np.float32), sr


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


def _resolve_source_path(corpus_dir: Path, raw_path: str) -> Optional[Path]:
    p = Path(raw_path)
    for candidate in (p if p.is_absolute() else corpus_dir / p, corpus_dir / "downloads" / p.name):
        if candidate.is_file():
            return candidate
    return None


def _table_columns(conn: sqlite3.Connection, table: str) -> set[str]:
    rows = conn.execute(f"PRAGMA table_info({table})").fetchall()
    return {str(r[1]) for r in rows}


def _auto_extract_ref_clip(corpus_dir: Path) -> Optional[Path]:
    """Extract a clean ~6s reference WAV from corpus.db + downloads/ via ffmpeg."""
    if shutil.which("ffmpeg") is None:
        return None

    db_path = corpus_dir / "corpus.db"
    downloads_dir = corpus_dir / "downloads"
    target_src: Optional[Path] = None
    start_sec = 0.0
    dur_sec = 6.0

    if db_path.is_file():
        conn = sqlite3.connect(str(db_path))
        conn.row_factory = sqlite3.Row
        try:
            tables = {
                str(r[0])
                for r in conn.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()
            }
            sources_map: Dict[int, str] = {}
            if "sources" in tables:
                for row in conn.execute("SELECT id, source_file FROM sources"):
                    sources_map[int(row["id"])] = str(row["source_file"])

            if "word_clips" in tables:
                wc_cols = _table_columns(conn, "word_clips")
                sf_expr = "wc.source_file" if "source_file" in wc_cols else "''"
                rows = conn.execute(
                    f"""
                    SELECT wc.source_id, wc.word, wc.start_time, wc.end_time,
                           {sf_expr} AS clip_source_file
                    FROM word_clips wc
                    ORDER BY wc.source_id ASC, wc.start_time ASC, wc.end_time ASC
                    """
                ).fetchall()

                best_score: Optional[Tuple[float, Path, float, float]] = None
                cur_sid: Optional[int] = None
                cur_start = 0.0
                cur_end = 0.0
                cur_src = ""
                cur_words = 0

                def consider_group() -> None:
                    nonlocal best_score
                    if cur_words < 4 or cur_end <= cur_start:
                        return
                    dur = cur_end - cur_start
                    if dur < 3.5 or dur > 7.5:
                        return
                    resolved = _resolve_source_path(corpus_dir, cur_src)
                    if resolved is None:
                        return
                    dist = abs(dur - 6.0)
                    if best_score is None or dist < best_score[0]:
                        best_score = (dist, resolved, cur_start, min(6.5, dur))

                for r in rows:
                    word = str(r["word"] or "").strip()
                    st = float(r["start_time"])
                    et = float(r["end_time"])
                    sid = int(r["source_id"])
                    if not word or word.startswith("[") or word.startswith("*") or et <= st or st < 0.0:
                        consider_group()
                        cur_sid = None
                        cur_words = 0
                        continue
                    raw_src = str(r["clip_source_file"] or "") or sources_map.get(sid, "")
                    if cur_sid is None or sid != cur_sid or (st - cur_end) > 0.35 or (et - cur_start) > 6.5:
                        consider_group()
                        cur_sid = sid
                        cur_start = st
                        cur_end = et
                        cur_src = raw_src
                        cur_words = 1
                    else:
                        cur_end = max(cur_end, et)
                        cur_words += 1
                consider_group()

                if best_score is not None:
                    _, target_src, start_sec, dur_sec = best_score

            if target_src is None and sources_map:
                for raw_src in sources_map.values():
                    resolved = _resolve_source_path(corpus_dir, raw_src)
                    if resolved is not None:
                        target_src = resolved
                        start_sec = 2.0
                        dur_sec = 6.0
                        break
        finally:
            conn.close()

    if target_src is None and downloads_dir.is_dir():
        for ext in ("*.wav", "*.mp3", "*.m4a", "*.ogg", "*.flac", "*.mp4", "*.mkv", "*.webm"):
            found = sorted(downloads_dir.glob(ext))
            if found:
                target_src = found[0]
                start_sec = 2.0
                dur_sec = 6.0
                break

    if target_src is None:
        return None

    refs_dir = corpus_dir / "voice" / "refs"
    refs_dir.mkdir(parents=True, exist_ok=True)
    out_wav = refs_dir / "ref_auto.wav"

    cmd = [
        "ffmpeg",
        "-y",
        "-v",
        "error",
        "-ss",
        f"{max(0.0, start_sec):.3f}",
        "-t",
        f"{max(1.0, dur_sec):.3f}",
        "-i",
        str(target_src),
        "-vn",
        "-ac",
        "1",
        "-ar",
        str(SAMPLE_RATE),
        "-c:a",
        "pcm_s16le",
        str(out_wav),
    ]
    res = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if res.returncode == 0 and out_wav.is_file() and out_wav.stat().st_size > 4096:
        return out_wav
    out_wav.unlink(missing_ok=True)
    return None


def _resolve_manifest_ref_path(corpus_dir: Path, voice_dir: Path, raw_ref: str) -> Optional[Path]:
    p = Path(raw_ref)
    if p.is_absolute() and p.is_file():
        return p
    for base in (voice_dir, voice_dir / "refs", corpus_dir):
        cand = base / p
        if cand.is_file():
            return cand
    return None


def _resolve_reference_clip(
    corpus_dir: Path, manifest: Dict[str, Any], requested_tone: str
) -> Tuple[str, Path]:
    voice_dir = corpus_dir / "voice"
    refs_dir = voice_dir / "refs"
    refs_map = manifest.get("refs") if isinstance(manifest.get("refs"), dict) else {}

    tone_raw = (requested_tone or "auto").strip()
    tone_norm = tone_raw[4:] if tone_raw.lower().startswith("ref_") else tone_raw
    tone_norm = tone_norm.lower() or "auto"

    candidates = [tone_raw, tone_norm, f"ref_{tone_norm}", "auto", "ref_auto"]
    for key in candidates:
        entry = refs_map.get(key)
        if isinstance(entry, dict):
            raw_ref = entry.get("audio") or entry.get("wav")
            if raw_ref:
                p = _resolve_manifest_ref_path(corpus_dir, voice_dir, str(raw_ref))
                if p is not None:
                    used = key.removeprefix("ref_").lower() or tone_norm
                    return used, p
        elif isinstance(entry, str) and entry.strip():
            p = _resolve_manifest_ref_path(corpus_dir, voice_dir, entry.strip())
            if p is not None:
                used = key.removeprefix("ref_").lower() or tone_norm
                return used, p

    if refs_dir.is_dir():
        for name in [f"ref_{tone_norm}.wav", f"{tone_raw}.wav", f"{tone_norm}.wav", "ref_auto.wav", "auto.wav"]:
            p = refs_dir / name
            if p.is_file():
                return p.stem.removeprefix("ref_"), p

        wavs = sorted(refs_dir.glob("*.wav"))
        if wavs:
            p = wavs[0]
            return p.stem.removeprefix("ref_"), p

    extracted = _auto_extract_ref_clip(corpus_dir)
    if extracted is not None:
        return "auto", extracted

    raise FileNotFoundError(
        f"No reference audio found in {refs_dir} and auto-extraction from corpus.db/downloads failed."
    )


def _strip_word_annotations(segment_text: str) -> str:
    tokens = segment_text.split()
    cleaned: List[str] = []
    for tok in tokens:
        if tok.startswith("[") and tok.endswith("]"):
            cleaned.append(tok)
            continue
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
    """Split input into speech/pause/noise segments, keeping Chatterbox native tags inline."""
    segments: List[Dict[str, Any]] = []
    speech_buf: List[str] = []

    def flush_speech() -> None:
        nonlocal speech_buf
        joined = " ".join(part for part in speech_buf if part).strip()
        speech_buf = []
        if joined:
            clean = _strip_word_annotations(joined)
            if clean:
                segments.append({"kind": "speech", "text": clean})

    pos = 0
    for m in TAG_RE.finditer(text):
        before = text[pos : m.start()].strip()
        if before:
            speech_buf.append(before)

        raw_tag = m.group(0)
        is_bracket = raw_tag.startswith("[") and raw_tag.endswith("]")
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

        if is_bracket and name in CHATTERBOX_NATIVE_TAGS:
            speech_buf.append(f"[{name}]")
        elif name in PAUSE_NAMES:
            flush_speech()
            segments.append({"kind": "pause", "duration": dur})
        else:
            flush_speech()
            segments.append({"kind": "noise", "tag": name})
        pos = m.end()

    tail = text[pos:].strip()
    if tail:
        speech_buf.append(tail)
    flush_speech()

    return segments


def _extract_noise_clip(
    corpus_dir: Path, tag_name: str, np: Any, sf: Any, target_sr: int = SAMPLE_RATE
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

    src = _resolve_source_path(corpus_dir, raw_src)
    if src is None:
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
            str(target_sr),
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
        if sr != target_sr or len(wav) == 0:
            return None
        return wav.astype(np.float32)
    finally:
        tmp_wav.unlink(missing_ok=True)


def _crossfade_concat(chunks: List[Tuple[Any, bool]], np: Any, sr: int) -> Tuple[Any, List[Tuple[float, float]]]:
    """Concatenate `(audio_array, is_noise)` chunks with 20ms smooth crossfades."""
    if not chunks:
        return np.zeros(0, dtype=np.float32), []

    fade_samples = int(0.020 * sr)
    spans: List[Tuple[float, float]] = []
    out: Optional[Any] = None

    for arr, _is_noise in chunks:
        arr = arr.astype(np.float32)
        if out is None:
            spans.append((0.0, len(arr) / sr))
            out = arr
            continue

        ov = min(fade_samples, len(out) // 3, len(arr) // 3)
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
    raw_words = [
        w for w in seg_text.split() if w.strip() and not (w.startswith("[") and w.endswith("]"))
    ]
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
    sr: int,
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
            str(sr),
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


def synthesize_request(req: Dict[str, Any], cache: ChatterboxRuntimeCache) -> Dict[str, Any]:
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

    random.seed(seed_int)
    torch.manual_seed(seed_int)
    if torch.cuda.is_available():
        torch.cuda.manual_seed_all(seed_int)

    manifest = _load_voice_manifest(corpus_dir)
    requested_tone = str(options.get("tone") or "auto")
    tone_used, ref_wav = _resolve_reference_clip(corpus_dir, manifest, requested_tone)

    speed = float(options.get("speed") if options.get("speed") not in (None, "") else 1.0)
    guidance = float(options.get("guidance") if options.get("guidance") not in (None, "") else 3.0)
    if options.get("cfg_weight") not in (None, ""):
        cfg_weight = max(0.0, min(1.0, float(options["cfg_weight"])))
    else:
        cfg_weight = max(0.2, min(0.85, guidance / 6.0))

    if options.get("exaggeration") not in (None, ""):
        exaggeration = float(options["exaggeration"])
    else:
        exaggeration = 0.65

    segments = _parse_segments(text)
    if not segments:
        raise ValueError("no speakable tokens or pauses found in text")

    model, _ = cache.get_model()
    sr = int(getattr(model, "sr", SAMPLE_RATE) or SAMPLE_RATE)

    chunks: List[Tuple[Any, bool]] = []
    chunk_meta: List[Dict[str, Any]] = []

    for seg in segments:
        kind = seg["kind"]
        if kind == "pause":
            n = max(1, int(round(seg["duration"] * sr)))
            chunks.append((np.zeros(n, dtype=np.float32), False))
            chunk_meta.append(seg)
        elif kind == "noise":
            clip = _extract_noise_clip(corpus_dir, seg["tag"], np, sf, target_sr=sr)
            if clip is not None:
                chunks.append((clip, True))
            else:
                pause_s = 0.24 if seg["tag"] in {"breath", "sigh"} else 0.18
                chunks.append((np.zeros(int(pause_s * sr), dtype=np.float32), False))
            chunk_meta.append(seg)
        else:
            wav, out_sr = cache.synthesize_segment(
                text=seg["text"],
                ref_wav=ref_wav,
                cfg_weight=cfg_weight,
                exaggeration=exaggeration,
                options=options,
            )
            sr = out_sr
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
        final_dur = _apply_speed_and_export(tmp_raw, wav_final, mp3_final, speed, sr, sf)
    finally:
        tmp_raw.unlink(missing_ok=True)

    if raw_dur > 0.0 and final_dur > 0.0 and abs(final_dur - raw_dur) > 0.01:
        scale = final_dur / raw_dur
        for w in words:
            w["start"] = round(w["start"] * scale, 3)
            w["end"] = round(w["end"] * scale, 3)

    took = round(time.monotonic() - t0, 3)

    return {
        "audio_file": str(wav_final),
        "mp3_file": str(mp3_final),
        "duration": round(final_dur, 3),
        "sample_rate": sr,
        "seed": seed_str,
        "mode": "zero-shot",
        "backend": "chatterbox",
        "corpus": corpus_name or corpus_dir.name,
        "corpus_name": corpus_name or corpus_dir.name,
        "tone_used": tone_used,
        "took": took,
        "words": words,
    }


def run_http_server(bind_addr: str, cache: ChatterboxRuntimeCache) -> int:
    _import_runtime()
    _, dev = cache.get_model()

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
                        "backend": "chatterbox",
                        "variant": cache.variant,
                        "device": cache.device,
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
            sys.stderr.write(f"[chatterbox_worker] {self.address_string()} - {fmt % args}\n")

    server = ThreadingHTTPServer((host, port), Handler)
    sys.stderr.write(
        f"[chatterbox_worker] listening on http://{host}:{port} "
        f"(variant={cache.variant}, device={dev}, threads={cache.threads})\n"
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
        description="Chatterbox TTS inference worker (stdin JSON or persistent HTTP server)."
    )
    parser.add_argument(
        "--serve",
        metavar="HOST:PORT",
        default="",
        help="Run persistent HTTP server (e.g. 127.0.0.1:8799) instead of stdin/stdout mode",
    )
    parser.add_argument(
        "--variant",
        choices=["standard", "turbo"],
        default="standard",
        help="Chatterbox model variant: standard | turbo (default: standard)",
    )
    parser.add_argument(
        "--device",
        choices=["auto", "cuda", "cpu"],
        default="auto",
        help="Inference device: auto (ROCm/CUDA if available else CPU) | cuda | cpu (default: auto)",
    )
    parser.add_argument(
        "--threads",
        type=int,
        default=6,
        help="CPU torch intra-op thread count (default: 6)",
    )
    args = parser.parse_args()

    cache = ChatterboxRuntimeCache(
        variant=args.variant,
        device=args.device,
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
