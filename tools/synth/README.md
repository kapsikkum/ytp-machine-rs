# Qwen3-TTS-12Hz Training & Inference Toolkit

Tools for mining speech utterances from a `ytp-machine` corpus, fine-tuning `Qwen/Qwen3-TTS-12Hz-0.6B-Base` or `1.7B-Base` with LoRA on GPU, and exporting a standalone merged model for native Rust (`qwen_tts` Candle) CPU/GPU inference inside `ytp-machine` — plus an optional Python INT8 CPU worker (`qwen_worker.py`).

## 1. Install Dependencies

### Local Python GPU training + utterance mining

```bash
python3 -m venv .venv-train
source .venv-train/bin/activate
pip install -r tools/synth/requirements-train.txt
```

> `ffmpeg` must be available on `PATH`. On CUDA GPUs, `flash-attn` is optional and used automatically when installed.

### Optional Python CPU worker (only if not using built-in Rust Candle inference)

```bash
python3 -m venv .venv-cpu
source .venv-cpu/bin/activate
pip install -r tools/synth/requirements-cpu.txt
```

## 2. Prepare / Train a Corpus Voice (Local Python GPU)

### Option A: Zero-shot reference mining only (no GPU required)

Extracts clean 2.5–10s 24 kHz mono utterances from `corpus.db`, selects curated tone clips (`ref_auto.wav`, `ref_calm.wav`, `ref_lively.wav`, `ref_storytelling.wav`) into `<corpus>/voice/refs/`, and writes `<corpus>/voice/voice.json`:

```bash
./tools/synth/train_qwen_voice.py --corpus /path/to/corpus --mine-only
```

### Option B: LoRA fine-tuning + merged model export

Mines up to `--max-utterances` (default `400`) clean utterances, fine-tunes a PEFT LoRA adapter on `model.talker`, and (by default, via `--merge-model`) merges the LoRA weights (`merge_and_unload()`) into a ready-to-run standalone model directory:

```bash
./tools/synth/train_qwen_voice.py \
  --corpus /path/to/corpus \
  --model 0.6b \
  --epochs 10 \
  --rank 16 \
  --alpha 32 \
  --lr 1e-4 \
  --batch-size 4 \
  --grad-accum 4
```

Outputs inside `<corpus>/voice/`:
- `refs/ref_auto.wav`, `refs/ref_calm.wav`, `refs/ref_lively.wav`, `refs/ref_storytelling.wav`
- `voice.json` (`backend: "qwen3-tts"`, `base_model`, `model_size`, `sample_rate: 24000`, `lora_rank`, `lora_config`, `merged_model: "model"`, `tones`, `refs`)
- `adapter.safetensors` + `adapter_config.json`
- `model/` — merged standalone `model.safetensors`, `config.json`, tokenizer files, and `speech_tokenizer/` for native Rust Candle inference

Pass `--no-merge-model` to skip exporting `<corpus>/voice/model/` (keeps only the compact LoRA adapter), or `--model 1.7b` for `Qwen/Qwen3-TTS-12Hz-1.7B-Base` (or any HuggingFace repo ID).

## 3. Native Rust CPU/GPU Inference (`ytp-machine`)

When `<corpus>/voice/model/` is present, the native Rust `qwen_tts` Candle engine inside `ytp-machine` loads the fine-tuned corpus weights, `config.json`, tokenizer files, and `voice/refs/*.wav` directly in-process on CPU or GPU — no Python environment or external sidecar required.

- **Fine-tuned mode**: reads `<corpus>/voice/model/` directly with curated reference clips from `<corpus>/voice/refs/`.
- **Zero-shot mode**: if only `voice/refs/*.wav` + `voice/voice.json` exist (from `--mine-only`), uses the base model with the curated reference clips.

If packing a compact bundle with `ytp-machine corpus pack` (which validates `voice/voice.json`, `voice/adapter.safetensors`, and `voice/refs/*.wav`), remove `adapter_config.json` and `voice/model/` before packing, or transfer `<corpus>/voice/model/` directly to the target corpus directory.

```bash
rm -f /path/to/corpus/voice/adapter_config.json
ytp-machine corpus pack /path/to/corpus my-voice.tar.zst
ytp-machine corpus install my-voice.tar.zst
```

## 4. Optional Python CPU Quantized Worker (`qwen_worker.py`)

If you prefer an external Python INT8-quantized worker instead of the built-in Rust Candle engine:

### Persistent HTTP server mode (warm model & prompt cache)

```bash
./tools/synth/qwen_worker.py \
  --serve 127.0.0.1:8799 \
  --quantize int8 \
  --threads 6 \
  --model 0.6b
```

Endpoints:
- `GET /health` — runtime status & loaded `(model, adapter)` cache keys.
- `POST /generate` — accepts `{ "text", "corpus", "corpus_dir", "output_dir", "options" }`.

Configure `ytp-server` with:

```bash
export YTP_SYNTH_URL="http://127.0.0.1:8799"
```

### One-shot `YTP_SYNTH_CMD` mode (stdin JSON -> stdout JSON)

```bash
export YTP_SYNTH_CMD="/path/to/ytp-machine-rs/tools/synth/qwen_worker.py"
```

Test directly:

```bash
echo '{"text":"Hello [pause=0.5] world *breath*","corpus_dir":"/path/to/corpus","options":{"tone":"auto","speed":1.0}}' \
  | ./tools/synth/qwen_worker.py --quantize int8 --threads 6
```

Supported inline tags:
- `[pause]` / `[pause=0.7]` / `[break=0.5]` / `[sil]` — inserts silence.
- `[breath]`, `[laugh]`, `[sigh]`, `*noise*`, etc. — pulls matching `noise_clips` from `corpus.db` with 25 ms crossfades (falls back to a brief natural pause if no clip is present).
