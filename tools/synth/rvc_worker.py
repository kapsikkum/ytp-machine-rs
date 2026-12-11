#!/usr/bin/env python3
"""
Kokoro-82M ONNX (British English TTS) + Applio RVC v2 voice conversion worker for ytp-machine.

Supports two modes matching tools/synth/chatterbox_worker.py:
  1. One-shot stdin -> stdout JSON mode (default, for YTP_SYNTH_CMD):
       echo '{"text":"hello","corpus_dir":"/path/to/corpus"}' | ./rvc_worker.py
  2. Persistent HTTP server mode (--serve 127.0.0.1:8799):
       ./rvc_worker.py --serve 127.0.0.1:8799 --device auto --threads 4
     Exposes GET /health and POST /generate with hot Kokoro ONNX + warm Applio VoiceConverter.
"""

from __future__ import annotations

import argparse
import contextlib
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
import urllib.request
import uuid
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

KOKORO_SAMPLE_RATE = 24000
DEFAULT_APPLIO_DIR = "/mnt/hdd-7200-2tb/tmp/Applio"
DEFAULT_KOKORO_DIR = "/mnt/hdd-7200-2tb/tmp/kokoro"
KOKORO_RELEASE_BASE = (
    "https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0"
)
KOKORO_MODEL_FILE = "kokoro-v1.0.onnx"
KOKORO_VOICES_FILE = "voices-v1.0.bin"

TAG_RE = re.compile(r"(\[[A-Za-z0-9_.\-= ]+\]|\*[A-Za-z0-9_ ]+\*)")
WORD_ANNOT_RE = re.compile(r"(\^(?:[+-]?\d+|[A-Ga-g][#b]?\d))?(?:\{[^}]*\})?")
PAUSE_NAMES = {"pause", "break", "sil", "silence"}

TONE_TO_KOKORO_VOICE = {
    "auto": "bm_george",
    "ref_auto": "bm_george",
    "calm": "bm_daniel",
    "ref_calm": "bm_daniel",
    "lively": "bm_fable",
    "ref_lively": "bm_fable",
    "storytelling": "bm_lewis",
    "ref_storytelling": "bm_lewis",
}
EXPLICIT_VOICE_PREFIXES = ("bm_", "bf_", "am_", "af_")


@contextlib.contextmanager
def _pushd(path: Path):
    prev = Path.cwd()
    os.chdir(str(path))
    try:
        yield
    finally:
        os.chdir(str(prev))


def _import_base_runtime():
    missing: List[str] = []
    for mod, pkg in [
        ("numpy", "numpy"),
        ("soundfile", "soundfile"),
        ("kokoro_onnx", "kokoro-onnx"),
    ]:
        try:
            __import__(mod)
        except ImportError:
            missing.append(pkg)
    if missing:
        raise RuntimeError(
            "Missing Kokoro TTS inference dependencies: "
            + ", ".join(missing)
            + ". Install with:\n"
            + "  pip install kokoro-onnx numpy soundfile"
        )

    import numpy as np
    import soundfile as sf
    from kokoro_onnx import Kokoro

    return np, sf, Kokoro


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


def _download_atomic(url: str, dest: Path) -> None:
    dest.parent.mkdir(parents=True, exist_ok=True)
    part = dest.with_name(f"{dest.name}.part.{os.getpid()}.{threading.get_ident()}")
    sys.stderr.write(f"[rvc_worker] downloading {url} -> {dest}\n")
    sys.stderr.flush()
    try:
        req = urllib.request.Request(url, headers={"User-Agent": "ytp-machine-rvc-worker/1.0"})
        with urllib.request.urlopen(req, timeout=120) as resp, open(part, "wb") as fh:
            shutil.copyfileobj(resp, fh, length=1024 * 1024)
            fh.flush()
            os.fsync(fh.fileno())
        if part.stat().st_size == 0:
            raise RuntimeError(f"Downloaded empty file from {url}")
        os.replace(str(part), str(dest))
    except Exception:
        part.unlink(missing_ok=True)
        raise


def _ensure_kokoro_assets(kokoro_dir: Path) -> Tuple[Path, Path]:
    model_path = kokoro_dir / KOKORO_MODEL_FILE
    voices_path = kokoro_dir / KOKORO_VOICES_FILE
    if not model_path.is_file() or model_path.stat().st_size == 0:
        _download_atomic(f"{KOKORO_RELEASE_BASE}/{KOKORO_MODEL_FILE}", model_path)
    if not voices_path.is_file() or voices_path.stat().st_size == 0:
        _download_atomic(f"{KOKORO_RELEASE_BASE}/{KOKORO_VOICES_FILE}", voices_path)
    return model_path, voices_path


def _resolve_kokoro_voice(requested_tone: str) -> str:
    raw = (requested_tone or "auto").strip()
    lowered = raw.lower()
    if lowered in TONE_TO_KOKORO_VOICE:
        return TONE_TO_KOKORO_VOICE[lowered]
    if lowered.startswith(EXPLICIT_VOICE_PREFIXES):
        return lowered
    stripped = lowered.removeprefix("ref_")
    if stripped in TONE_TO_KOKORO_VOICE:
        return TONE_TO_KOKORO_VOICE[stripped]
    return "bm_george"


class RvcRuntimeCache:
    """Thread-safe cache for hot Kokoro ONNX TTS and warm Applio RVC v2 VoiceConverter."""

    def __init__(
        self,
        applio_dir: Path,
        kokoro_dir: Path,
        device: str,
        threads: int,
    ) -> None:
        self.applio_dir = applio_dir.expanduser().resolve()
        self.kokoro_dir = kokoro_dir.expanduser().resolve()
        self.device_arg = device
        self.threads = threads
        self._lock = threading.RLock()
        self._kokoro_lock = threading.Lock()
        self._rvc_lock = threading.Lock()
        self._kokoro: Any = None
        self._vc: Any = None
        self._load_audio_infer: Any = None
        self._torch: Any = None
        self._resolved_device: Optional[str] = None
        self._tuned = False

    @property
    def device(self) -> str:
        return self._resolved_device or self.device_arg

    def loaded_keys(self) -> List[str]:
        keys: List[str] = []
        with self._lock:
            if self._kokoro is not None:
                keys.append("kokoro-v1.0")
            if self._vc is not None and getattr(self._vc, "loaded_model", None):
                keys.append(f"rvc:{Path(self._vc.loaded_model).name}@{self.device}")
        return keys

    def get_kokoro(self) -> Any:
        _, _, Kokoro = _import_base_runtime()
        with self._lock:
            if self._kokoro is not None:
                return self._kokoro
            if self.threads > 0:
                os.environ.setdefault("OMP_NUM_THREADS", str(self.threads))
                os.environ.setdefault("ORT_NUM_THREADS", str(self.threads))
            model_path, voices_path = _ensure_kokoro_assets(self.kokoro_dir)
            self._kokoro = Kokoro(str(model_path), str(voices_path))
            return self._kokoro

    def _ensure_voice_converter(self) -> Tuple[Any, Any, Any]:
        with self._lock:
            if self._vc is not None and self._load_audio_infer is not None and self._torch is not None:
                return self._vc, self._load_audio_infer, self._torch

            if not self.applio_dir.is_dir():
                raise FileNotFoundError(f"Applio directory not found: {self.applio_dir}")

            try:
                import torch
            except ImportError as exc:
                raise RuntimeError("PyTorch is required for RVC inference") from exc

            dev = _resolve_device(torch, self.device_arg)
            self._resolved_device = dev
            if dev == "cpu" and not self._tuned:
                _apply_cpu_tuning(torch, self.threads)
                self._tuned = True

            applio_str = str(self.applio_dir)
            if applio_str not in sys.path:
                sys.path.insert(0, applio_str)

            with _pushd(self.applio_dir), contextlib.redirect_stdout(sys.stderr):
                from rvc.configs.config import inference_config
                from rvc.infer.infer import VoiceConverter
                from rvc.lib.utils import load_audio_infer

                cfg = inference_config()
                if dev == "cpu":
                    cfg.device = "cpu"
                    cfg.gpu_name = None
                    cfg.x_pad, cfg.x_query, cfg.x_center, cfg.x_max = cfg.device_config()
                elif dev == "cuda":
                    if not str(cfg.device).startswith("cuda"):
                        cfg.device = "cuda:0"
                        cfg.x_pad, cfg.x_query, cfg.x_center, cfg.x_max = cfg.device_config()
                self._vc = VoiceConverter(config=cfg)
                self._load_audio_infer = load_audio_infer
                self._torch = torch

            return self._vc, self._load_audio_infer, self._torch

    def prepare_rvc(self, rvc_pth: Path) -> int:
        vc, _, _ = self._ensure_voice_converter()
        with self._rvc_lock:
            with _pushd(self.applio_dir), contextlib.redirect_stdout(sys.stderr):
                vc.get_vc(str(rvc_pth), sid=0)
                if not vc.hubert_model or vc.last_embedder_model != "contentvec":
                    vc.load_hubert("contentvec")
                    vc.last_embedder_model = "contentvec"
            return int(vc.tgt_sr or KOKORO_SAMPLE_RATE)

    def synthesize_kokoro(self, text: str, voice: str, speed: float) -> Tuple[Any, int]:
        np, _, _ = _import_base_runtime()
        kokoro = self.get_kokoro()
        with self._kokoro_lock:
            samples, sr = kokoro.create(text, voice=voice, speed=speed, lang="en-gb")
        arr = np.asarray(samples, dtype=np.float32)
        if arr.ndim > 1:
            arr = arr.squeeze()
        if arr.ndim > 1:
            arr = arr.mean(axis=0 if arr.shape[0] <= 8 else -1)
        return arr.astype(np.float32), int(sr or KOKORO_SAMPLE_RATE)

    def convert_rvc(
        self,
        kokoro_wav: Any,
        kokoro_sr: int,
        rvc_pth: Path,
        rvc_index: Optional[Path],
        pitch: int,
        index_rate: float,
        protect: float = 0.33,
        rms_mix_rate: float = 0.25,
    ) -> Tuple[Any, int]:
        np, sf, _ = _import_base_runtime()
        vc, load_audio_infer, _ = self._ensure_voice_converter()

        with tempfile.NamedTemporaryFile(suffix=".wav", delete=False) as tf:
            tmp_in = Path(tf.name)
        try:
            sf.write(str(tmp_in), kokoro_wav, kokoro_sr, subtype="PCM_16")
            with self._rvc_lock:
                with _pushd(self.applio_dir), contextlib.redirect_stdout(sys.stderr):
                    vc.get_vc(str(rvc_pth), sid=0)
                    if not vc.hubert_model or vc.last_embedder_model != "contentvec":
                        vc.load_hubert("contentvec")
                        vc.last_embedder_model = "contentvec"

                    audio = load_audio_infer(str(tmp_in), 16000)
                    audio_max = np.abs(audio).max() / 0.95
                    if audio_max > 1:
                        audio = audio / audio_max

                    file_index = str(rvc_index) if rvc_index is not None and rvc_index.is_file() else ""
                    eff_index_rate = float(index_rate) if file_index else 0.0

                    audio_opt = vc.vc.pipeline(
                        model=vc.hubert_model,
                        net_g=vc.net_g,
                        sid=0,
                        audio=audio,
                        pitch=int(pitch),
                        f0_method="rmvpe",
                        file_index=file_index,
                        index_rate=eff_index_rate,
                        pitch_guidance=vc.use_f0,
                        volume_envelope=float(rms_mix_rate),
                        version=vc.version,
                        protect=float(protect),
                        f0_autotune=False,
                        f0_autotune_strength=1.0,
                        proposed_pitch=False,
                        proposed_pitch_threshold=155.0,
                    )
                    tgt_sr = int(vc.tgt_sr or KOKORO_SAMPLE_RATE)
        finally:
            tmp_in.unlink(missing_ok=True)

        out = np.asarray(audio_opt, dtype=np.float32)
        if out.ndim > 1:
            out = out.squeeze()
        return out, tgt_sr


def _resolve_source_path(corpus_dir: Path, raw_path: str) -> Optional[Path]:
    p = Path(raw_path)
    for candidate in (p if p.is_absolute() else corpus_dir / p, corpus_dir / "downloads" / p.name):
        if candidate.is_file():
            return candidate
    return None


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
    """Split input into speech, pause, and corpus-noise segments."""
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
    corpus_dir: Path, tag_name: str, np: Any, sf: Any, target_sr: int
) -> Optional[Any]:
    db_path = corpus_dir / "corpus.db"
    if not db_path.is_file() or shutil.which("ffmpeg") is None:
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


def _export_wav_and_mp3(
    combined: Any,
    wav_final: Path,
    mp3_final: Path,
    sr: int,
    sf: Any,
) -> float:
    if shutil.which("ffmpeg") is None:
        raise RuntimeError("ffmpeg binary is required on PATH to encode MP3 output")

    sf.write(str(wav_final), combined, sr, subtype="PCM_16")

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


def synthesize_request(req: Dict[str, Any], cache: RvcRuntimeCache) -> Dict[str, Any]:
    t0 = time.monotonic()
    np, sf, _ = _import_base_runtime()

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
    np.random.seed(seed_int)

    requested_tone = str(options.get("tone") or "auto")
    voice_used = _resolve_kokoro_voice(requested_tone)
    speed = max(0.25, min(4.0, float(options.get("speed") if options.get("speed") not in (None, "") else 1.0)))
    pitch = int(options.get("pitch") if options.get("pitch") not in (None, "") else 0)

    segments = _parse_segments(text)
    if not segments:
        raise ValueError("no speakable tokens or pauses found in text")

    voice_dir = corpus_dir / "voice"
    rvc_pth = voice_dir / "rvc.pth"
    rvc_index = voice_dir / "rvc.index"
    has_rvc = rvc_pth.is_file()

    cache.get_kokoro()
    if has_rvc:
        target_sr = cache.prepare_rvc(rvc_pth)
        index_path: Optional[Path] = rvc_index if rvc_index.is_file() else None
        index_rate = 0.65 if index_path is not None else 0.0
        mode = "rvc-v2"
    else:
        target_sr = KOKORO_SAMPLE_RATE
        index_path = None
        index_rate = 0.0
        mode = "kokoro-only"

    chunks: List[Tuple[Any, bool]] = []
    chunk_meta: List[Dict[str, Any]] = []

    for seg in segments:
        kind = seg["kind"]
        if kind == "pause":
            n = max(1, int(round(seg["duration"] * target_sr)))
            chunks.append((np.zeros(n, dtype=np.float32), False))
            chunk_meta.append(seg)
        elif kind == "noise":
            clip = _extract_noise_clip(corpus_dir, seg["tag"], np, sf, target_sr=target_sr)
            if clip is not None:
                chunks.append((clip, True))
            else:
                pause_s = 0.24 if seg["tag"] in {"breath", "sigh"} else 0.18
                chunks.append((np.zeros(int(pause_s * target_sr), dtype=np.float32), False))
            chunk_meta.append(seg)
        else:
            kokoro_wav, kokoro_sr = cache.synthesize_kokoro(
                text=seg["text"],
                voice=voice_used,
                speed=speed,
            )
            if has_rvc:
                wav, out_sr = cache.convert_rvc(
                    kokoro_wav=kokoro_wav,
                    kokoro_sr=kokoro_sr,
                    rvc_pth=rvc_pth,
                    rvc_index=index_path,
                    pitch=pitch,
                    index_rate=index_rate,
                    protect=0.33,
                    rms_mix_rate=0.25,
                )
                target_sr = out_sr
            else:
                wav = kokoro_wav
                target_sr = kokoro_sr
            chunks.append((wav, False))
            chunk_meta.append(seg)

    combined, spans = _crossfade_concat(chunks, np, target_sr)

    words: List[Dict[str, Any]] = []
    word_idx = 0
    for meta, (s_t, e_t) in zip(chunk_meta, spans):
        if meta["kind"] == "speech":
            w_spans, word_idx = _estimate_word_spans(meta["text"], s_t, e_t, word_idx)
            words.extend(w_spans)

    stem = f"synth_{int(time.time())}_{uuid.uuid4().hex[:8]}"
    wav_final = output_dir / f"{stem}.wav"
    mp3_final = output_dir / f"{stem}.mp3"

    final_dur = _export_wav_and_mp3(combined, wav_final, mp3_final, target_sr, sf)
    took = round(time.monotonic() - t0, 3)

    return {
        "audio_file": str(wav_final),
        "mp3_file": str(mp3_final),
        "duration": round(final_dur, 3),
        "sample_rate": target_sr,
        "seed": seed_str,
        "mode": mode,
        "backend": "kokoro+rvc",
        "corpus": corpus_name or corpus_dir.name,
        "corpus_name": corpus_name or corpus_dir.name,
        "tone_used": voice_used,
        "took": took,
        "words": words,
    }


def run_http_server(bind_addr: str, cache: RvcRuntimeCache) -> int:
    _import_base_runtime()
    cache.get_kokoro()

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
                        "backend": "kokoro+rvc",
                        "device": cache.device,
                        "threads": cache.threads,
                        "applio_dir": str(cache.applio_dir),
                        "kokoro_dir": str(cache.kokoro_dir),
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
            sys.stderr.write(f"[rvc_worker] {self.address_string()} - {fmt % args}\n")

    server = ThreadingHTTPServer((host, port), Handler)
    sys.stderr.write(
        f"[rvc_worker] listening on http://{host}:{port} "
        f"(device={cache.device}, threads={cache.threads}, "
        f"kokoro_dir={cache.kokoro_dir}, applio_dir={cache.applio_dir})\n"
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
        description="Kokoro-82M ONNX + Applio RVC v2 inference worker (stdin JSON or persistent HTTP server)."
    )
    parser.add_argument(
        "--serve",
        metavar="HOST:PORT",
        default="",
        help="Run persistent HTTP server (e.g. 127.0.0.1:8799) instead of stdin/stdout mode",
    )
    parser.add_argument(
        "--applio-dir",
        metavar="PATH",
        default=DEFAULT_APPLIO_DIR,
        help=f"Path to Applio repository (default: {DEFAULT_APPLIO_DIR})",
    )
    parser.add_argument(
        "--kokoro-dir",
        metavar="PATH",
        default=DEFAULT_KOKORO_DIR,
        help=f"Directory for Kokoro ONNX model and voices (default: {DEFAULT_KOKORO_DIR})",
    )
    parser.add_argument(
        "--device",
        choices=["auto", "cuda", "cpu"],
        default="auto",
        help="Inference device: auto | cuda | cpu (default: auto)",
    )
    parser.add_argument(
        "--threads",
        type=int,
        default=4,
        help="CPU thread count (default: 4)",
    )
    args = parser.parse_args()

    cache = RvcRuntimeCache(
        applio_dir=Path(args.applio_dir),
        kokoro_dir=Path(args.kokoro_dir),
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
