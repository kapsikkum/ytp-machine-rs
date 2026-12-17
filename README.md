# ytp-machine

Rust + SvelteKit rewrite of the **michael-rosen-says** (`ytp-machine`) YTP/YTPMV generator. Ships as a single static binary with an embedded SvelteKit web UI, CLI subcommands, and built-in Matrix/Discord chat bots — **5x–58x faster** than the Python implementation with **100% feature parity**.

Requires `ffmpeg` on `PATH` (tested with 8.0.1) or configured via `--ffmpeg <path>` / `YTP_FFMPEG`. API contract: [`docs/api.md`](docs/api.md).

## Overview & Feature Highlights

- **YTP (`/`)**: Word-stitching, pronunciation overrides (`pronunciations.csv`), sentence mixing, singing/pitch tracking (TD-PSOLA), channel vocoding, and 11 glitch/effect transforms.
- **YTPMV (`/ytpmv`)**:
  - Instant streaming preview (`POST /api/ytpmv/preview-stream`) alongside cached aligned window previews and full-quality export.
  - Classic 16:9 console/video grid layout, oscilloscopes, and retro console screens.
  - Emulated retro sound chips: NES 2A03, Game Boy, SNES S-DSP, Genesis/Mega Drive YM2612 + SN76489, AdLib/OPL2/OPL3, and C64 SID 6581/8580.
  - 5 real Mega Drive game drum kits (**Sonic 2**, **Sonic 3 & Knuckles**, **Streets of Rage 2**, **Thunder Force IV**, **Castlevania: Bloodlines** — 30 patches) plus 7 Mega Drive game FM basses.
  - Live mute/solo/voice switching during playback.
- **Studio NLE (`/studio`)**:
  - Fixed-viewport multi-track timeline editor with snapping, cross-track drag, multi-select, ripple delete, bounded 200-step undo/redo (`Ctrl+Z`, `Ctrl+Shift+Z`, `Ctrl+Y`), and keyboard shortcuts.
  - Interactive Picture-in-Picture (PiP) overlay (`Clip.place` bounding box), YTP effect presets + bypass + copy/paste, and per-note song editing.
  - Integrated **Mini Say**, **Mini YTPMV**, and **Media** side panels plus OS drag-and-drop import.
  - Project persistence via `GET /api/projects` and optimistic locking via `PATCH /api/projects/:id` (`revision`).
- **Synthesise (`/speak`)**:
  - Built-in pure-Rust **Qwen3-TTS** (`ytp-synth` using `qwen_tts` / Candle — CPU by default, optional `--features cuda`).
  - External worker bridge (`YTP_SYNTH_URL` or one-shot `YTP_SYNTH_CMD`) supporting:
    - **Kokoro-82M ONNX -> Applio RVC v2** (`tools/synth/rvc_worker.py`) for fast CPU voice conversion, with Colab GPU training notebook (`tools/synth/train_rvc_colab.ipynb`).
    - **Chatterbox** (`tools/synth/chatterbox_worker.py`).
    - **Qwen3-TTS LoRA** training & quantized CPU worker (`tools/synth/train_qwen_voice.py`, `tools/synth/qwen_worker.py`; see [`tools/synth/README.md`](tools/synth/README.md)).
- **Corpus, Media & Admin**:
  - **Corpus Editor (`/editor`)**: `.tar.zst` corpus bundles, tone measurement, noise clip detection, pronunciation overrides, and clip cache management.
  - **Splice Editor (`/splice`)**: Saved splice recipes and phoneme-level clip tuning.
  - **Media Library (`/media`)**: Per-user media uploads (up to 200 MB; video/audio/still allow-list).
  - **Admin (`/admin`)**: Multi-user RBAC (`admin`, `editor`, `creator`, `guest`), API tokens, audit log, and live bot management (`Bots` tab — config, start/stop/restart, 1-click service user).
  - **Chat Bots**: Built-in **Discord** and **Matrix** bots running in-process with `serve`.

## Performance (Release vs Python)

Measured on Linux (`cargo run --release -p ytp-ytpmv --example parity_bench`) against Python `ytp-machine` Linux medians:

| Workload | Rust (`--release`) | Python | Speedup |
|---|---:|---:|---:|
| `pronunciation_dictionary` | 24.65 ms | ~855 ms | **34.7×** |
| `midi_metadata_100_tracks_100000_notes` | 32.29 ms | ~436 ms | **13.5×** |
| `timeline_late_64_tracks_100000_notes` | 0.87 ms | ~9.8 ms | **11.3×** |
| `opl3_repeated_notes_4_tracks` | 9.00 ms | ~520 ms | **57.8×** |
| `validate_300_parts_10_corpora` | 0.32 ms | ~1.6 ms | **5.0×** |
| `sing_and_vocode_5s` (TD-PSOLA + vocoder) | 196.49 ms | — | **25× realtime** |
| `ytpmv_screen_md_1080p_60frames` (1080p) | 217.29 ms | — | **276 fps** |

## Packages & Installation

### Prebuilt Release Artifacts

Download prebuilt binaries and installers from GitHub Releases:

- **Debian / Ubuntu**: `.deb` package
- **Linux portable**: `AppImage` and `.tar.gz` archive
- **Windows**: `.exe` installer / `.zip` archive

### Docker / GHCR

Prebuilt container images are published to GitHub Container Registry:

```sh
docker pull ghcr.io/kapsikkum/ytp-machine-rs:latest
```

Run with Docker Compose using [`docker-compose.yml`](docker-compose.yml):

```sh
docker compose up -d
```

Or run the container directly:

```sh
docker run -d \
  --name ytp-machine \
  -p 8765:8765 \
  -v ytp_data:/data \
  ghcr.io/kapsikkum/ytp-machine-rs:latest
```

### Building from Source

Build the SvelteKit frontend first so `rust-embed` bundles `web/build` into the `ytp-machine` binary (if `web/build` is missing, the server still compiles and serves a "UI not built" page):

```sh
cd web && npm ci && npm run build && cd ..
cargo build --release -p ytp-server --locked
```

Enable optional CUDA acceleration for built-in Qwen3-TTS synthesis (`ytp-synth`):

```sh
cargo build --release -p ytp-server --locked --features cuda
```

Optional bot features (`matrix`, `discord`) are enabled by default and can be toggled with `--no-default-features` on `ytp-server`.

## Upgrading from Python `ytp-machine` (In-Place `data-server` Upgrade)

`ytp-machine-rs` can replace an existing Python `ytp-machine` (`data-server`) deployment in place without re-importing corpora or changing volume layouts:

1. **Swap the container image** to `ghcr.io/kapsikkum/ytp-machine-rs:latest`.
2. **Keep existing volume mounts**:
   - `/app/data` (auto-detected by `docker/entrypoint.sh`, or `/data`).
   - `/corpus:ro` (auto-seeds empty corpora on startup).
   - `/packs:ro` (auto-installs `.tar.zst` corpus packs).
   - Container runs as UID `1000:1000`, matching existing Python `data-server` file ownership.
   - `MRS_CORPUS` or `YTP_DEFAULT_CORPUS` selects the default corpus.
   - Legacy `michael_rosen.db` files are automatically migrated.
3. **Reverse proxy headers**: If running behind Caddy, Nginx, or Traefik with HTTPS, set:
   ```sh
   YTP_TRUST_PROXY=true
   YTP_SECURE_COOKIES=true
   ```
4. **First-run authentication**:
   - On first start with an empty `app.db`, check container logs for the one-time `http://<host>/setup?token=...` URL to create the initial admin account, or run:
     ```sh
     ytp-machine user create --admin
     ```
     (or `ytp-machine user create <name> --role admin`).
5. **Matrix & Discord bots**:
   - Bots are built into `ytp-machine serve`, so no separate Python `ytp-machine-bot` container is needed.
   - Existing `bot.env` `MATRIX_*` variables are accepted as fallbacks for `YTP_MATRIX_*`.
   - Create a `bot` service account in `app.db` (or set `YTP_BOT_USER`) with a role that permits generation (e.g. `creator` or `editor`):
     ```sh
     ytp-machine user create bot --role creator
     ```
6. **Backups**: Include `app.db` (users, sessions, projects, audit log, tokens) alongside `corpora/*/corpus.db`.

## Workspace Layout

- `crates/ytp-core`: shared types (errors, events, timeline model, 200-step undo `History`)
- `crates/ytp-text`: tokenizer, embedded CMUdict phonemes, number words, effects markup
- `crates/ytp-splice`: clip selection, phoneme splicing, timeline planning (Python-compatible RNG)
- `crates/ytp-music`: MIDI parsing, pitch tracking / TD-PSOLA singing, channel vocoder, retro sound chips (YM2612, NES 2A03, SN76489, SNES S-DSP, Game Boy, OPL2/OPL3, SID 6581/8580), Mega Drive drum kits & FM basses, mastering
- `crates/ytp-ytpmv`: YTPMV orchestration, recommendations, mixing, console screens, oscilloscopes, 16:9 video grid, streaming preview
- `crates/ytp-media`: `ffmpeg` probing, clip cutting, rendering, and preview window pipeline
- `crates/ytp-encode`: encoding presets (`matrix`, `hq`, Discord size targets) and target sizing
- `crates/ytp-render`: timeline composition, sequence rendering, PiP overlay layout, proxy generation
- `crates/ytp-synth`: native pure-Rust Qwen3-TTS inference (`qwen_tts` / Candle, CPU + optional `cuda`) and external synth worker bridge (`YTP_SYNTH_URL` / `YTP_SYNTH_CMD`)
- `crates/ytp-auth`: users, RBAC roles/permissions, sessions, API tokens, audit log (`app.db`)
- `crates/ytp-corpus`: `.tar.zst` corpus bundles, corpus SQLite databases, tone & noise analysis
- `crates/ytp-bot`: built-in Matrix and Discord chat bots
- `crates/ytp-server`: `ytp-machine` binary (Axum HTTP/WebSocket server + `serve`, `user`, `corpus`, `ytpmv`, `midi`, `bot` CLI subcommands)
- `web/`: SvelteKit frontend (`web/build` is embedded at compile time)
- `tools/synth/`: RVC v2 (`rvc_worker.py`, `train_rvc_colab.ipynb`), Chatterbox (`chatterbox_worker.py`), and Qwen3-TTS LoRA/CPU (`train_qwen_voice.py`, `qwen_worker.py`) scripts
- `tools/text/export_data.py`: regenerates vendored CMUdict/tables and test fixtures
- `packaging/`: Linux (`.deb`, `AppImage`, `.tar.gz`) and Windows packaging assets
- `docker/`: container entrypoint (`docker/entrypoint.sh`) and runtime helpers (alongside root [`Dockerfile`](Dockerfile) and [`docker-compose.yml`](docker-compose.yml))

## Running, Chat Bots, and Testing

### Running the Server & CLI

Start the server locally:

```sh
cargo run -p ytp-server -- serve --data-dir ./data
```

Common `ytp-machine` CLI flags and environment variables:

| Flag | Environment Variable | Default | Description |
|---|---|---|---|
| `--data-dir <PATH>` | `YTP_DATA_DIR` | `./data` | Directory holding `app.db` and `corpora/` |
| `--bind <ADDR>` | `YTP_BIND` | `127.0.0.1:8765` | HTTP/WebSocket listen address |
| `--ffmpeg <PATH>` | `YTP_FFMPEG` | `ffmpeg` on `PATH` | Path to `ffmpeg` binary |
| `--job-workers <N>` | `YTP_JOB_WORKERS` | `2` | Max concurrent render jobs across users |
| `--allowed-origin <URL>` | `YTP_ALLOWED_ORIGINS` | — | Extra allowed WebSocket origins (e.g. `http://localhost:5173` for Vite dev) |
| `--trust-proxy` | `YTP_TRUST_PROXY` | `false` | Trust `X-Forwarded-For` / `X-Forwarded-Host` |
| `--secure-cookies` | `YTP_SECURE_COOKIES` | `false` | Always set `Secure` on session cookies |
| `--clip-cache-mb <MB>` | `YTP_CLIP_CACHE_MB` | `500` | Cut-clip disk cache limit in MB (`0` disables) |
| — | `YTP_SYNTH_URL` | — | Persistent HTTP external synth worker URL (e.g. `http://127.0.0.1:8799`) |
| — | `YTP_SYNTH_CMD` | — | One-shot external synth worker command |
| — | `YTP_DEFAULT_CORPUS` / `MRS_CORPUS` | — | Default corpus name |

User & corpus management commands:

```sh
ytp-machine user create alice --role editor
ytp-machine user reset-password alice
ytp-machine corpus pack /path/to/corpus my-voice.tar.zst
ytp-machine corpus install my-voice.tar.zst
```

### Chat Bots

`ytp-machine serve` runs Matrix and Discord bots in the same process whenever their credentials are set in the environment. Connection errors are logged, reported in `GET /api/admin/bots`, and retried with backoff without stopping the server. Full variable reference: [`docs/api.md#chat-bots`](docs/api.md#chat-bots).

Both bots run jobs as a service account (`bot` by default; override with `YTP_BOT_USER`) and authorize callers via `YTP_BOT_DEFAULT_ROLE` (`guest` unless set; `guest` can run `say`, `voices` and `voice` — `voice` only changes your own voice, tracked per user; `mv` requires `generate.ytpmv` + `export.render`):

```sh
ytp-machine user create bot --role creator
```

#### Discord

1. Create an application at <https://discord.com/developers/applications> and copy the bot token into `YTP_DISCORD_TOKEN`.
   - Slash commands need no privileged intents, and no `!ytp` prefix.
   - Under **Installation -> Installation Contexts**, enable **Guild Install** and **User Install** so `/ytp` also works outside servers the bot is invited to (DMs, group DMs, servers a user installs the app into themselves). Under **Default Install Settings** give the guild install the `bot` + `applications.commands` scopes and the user install the `applications.commands` scope.
   - To enable `!ytp ...` prefix commands or remember channel MIDI uploads for `/ytp mv`, enable **Message Content Intent** in the Discord portal and set `YTP_DISCORD_PREFIX_COMMANDS=1` (or `YTP_DISCORD_MESSAGE_CONTENT=1` for MIDI memory only).
2. Invite the bot via **OAuth2 -> URL Generator** with scopes `bot` + `applications.commands` and permissions *View Channels*, *Send Messages*, *Attach Files*, *Read Message History* (plus *Add Reactions* for `!ytp` 👀 acknowledgements). Users add the user install from the app profile or the *Add Apps* picker in a DM.
3. Environment variables:

   ```sh
   YTP_DISCORD_TOKEN=...
   YTP_DISCORD_GUILDS=123456789012345678        # allowed guild / channel / user IDs;
   YTP_DISCORD_CHANNELS=...                     # any match permits, none set = everyone
   YTP_DISCORD_ROLES=111...=editor,222...=creator
   YTP_BOT_DEFAULT_ROLE=creator
   ```

Commands register globally on startup (for DMs and user installs) and per-guild in every server the bot is in (instant visibility there; a changed global command can otherwise take up to an hour to reach clients): `/ytp say`, `/ytp mv`, `/ytp mv-info`, `/ytp voices`, `/ytp voice`, `/ytp queue`, `/ytp help`. `/ytp` works in servers the bot is installed into and in a DM with the bot (shared server); with a user install (default on, `YTP_DISCORD_USER_INSTALL=0` or the Admin -> Bots *slash in DMs & group DMs* toggle to turn off) it also works in group DMs and in any server the invoking user installed the app into themselves. If the portal app has not enabled User Install, startup logs a warning and re-registers guild + bot-DM only, so servers keep working. The allow-lists above gate DMs too: a guilds-only list blocks DMs unless the user ID is also in `YTP_DISCORD_USERS` (any match permits). In a DM/group DM the user's Discord roles are taken from the guilds they share with the bot (cache only; otherwise the default role). `/ytp mv` uses an attached `.mid` (up to 2 MB) or the most recent MIDI posted in the channel. Uploads target 10 MB (DMs and group DMs included), or 25/50 MB depending on server boost level.

#### Matrix

1. Create a non-admin bot account on your Matrix homeserver.
2. Environment variables (`MATRIX_*` from legacy `bot.env` files are accepted as fallbacks for `YTP_MATRIX_*`):

   ```sh
   YTP_MATRIX_HOMESERVER=https://matrix.example.org
   YTP_MATRIX_USER=@ytp:example.org
   YTP_MATRIX_PASSWORD=...        # or YTP_MATRIX_TOKEN=<access token>
   YTP_MATRIX_USERS=@you:example.org,*:friends.example   # allowed users / invites
   YTP_MATRIX_ROOMS=!abc:example.org                    # allowed rooms
   ```

   Password logins persist to `<data>/matrix/session.json` so restarts reuse the same device.
3. Invite the bot to an **unencrypted** room (E2EE is not supported). Run `!ytp help`; `!ytp mv` uses a MIDI posted in or replied to in the room, and in 1:1 rooms plain text acts as `say`. Videos encode with the `matrix` preset.

### Testing

```sh
cargo test
cargo clippy --all-targets
```

Frontend checks (from `web/`):

```sh
npm --prefix web run check
```
