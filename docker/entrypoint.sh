#!/bin/sh
set -eu

# Determine DATA_DIR: explicit YTP_DATA_DIR > non-empty or mounted /app/data > /data.
if [ -n "${YTP_DATA_DIR:-}" ]; then
    DATA_DIR="$YTP_DATA_DIR"
elif mountpoint -q /app/data 2>/dev/null || { [ -d /app/data ] && [ -n "$(ls -A /app/data 2>/dev/null)" ]; }; then
    DATA_DIR="/app/data"
else
    DATA_DIR="/data"
fi
export YTP_DATA_DIR="$DATA_DIR"

mkdir -p "$DATA_DIR"

# In-place Python ytp-machine migration: pack legacy michael_rosen.db + media into corpora/michael-rosen.
if [ -f "$DATA_DIR/michael_rosen.db" ] && [ ! -d "$DATA_DIR/corpora/michael-rosen" ]; then
    ytp-machine --data-dir "$DATA_DIR" corpus seed-directory "$DATA_DIR" --name michael-rosen || true
fi

# Seed /corpus when mounted with files and no corpus.db exists yet under $DATA_DIR/corpora.
if [ -d /corpus ] && [ -n "$(ls -A /corpus 2>/dev/null)" ]; then
    has_corpus=0
    for db in "$DATA_DIR"/corpora/*/corpus.db; do
        if [ -f "$db" ]; then
            has_corpus=1
            break
        fi
    done
    if [ "$has_corpus" -eq 0 ]; then
        if [ -n "${MRS_CORPUS:-}" ]; then
            ytp-machine --data-dir "$DATA_DIR" corpus seed-directory /corpus --name "$MRS_CORPUS" || true
        else
            ytp-machine --data-dir "$DATA_DIR" corpus seed-directory /corpus || true
        fi
    fi
fi

# Auto-install corpus packs from /packs, skipping already-installed slugs.
if [ -d /packs ]; then
    for pack in /packs/*.tar.zst /packs/*.tar.gz /packs/*.zip; do
        [ -f "$pack" ] || continue
        base="$(basename "$pack")"
        slug="$(printf '%s' "$base" | tr '[:upper:]' '[:lower:]' | sed -E 's/\.(tar\.zst|tzst|tar\.gz|tgz|tar|zst|zip)$//; s/[^a-z0-9_]+/-/g; s/^[-_]+|[-_]+$//g')"
        [ -n "$slug" ] || slug="corpus"
        if [ -d "$DATA_DIR/corpora/$slug" ]; then
            continue
        fi
        ytp-machine --data-dir "$DATA_DIR" corpus install "$pack" || true
    done
fi

case "${1:-}" in
    ""|-*)
        exec ytp-machine --data-dir "$DATA_DIR" serve --bind "${YTP_BIND:-0.0.0.0:8765}" "$@"
        ;;
    serve|user|corpus|ytpmv|midi|bot)
        exec ytp-machine --data-dir "$DATA_DIR" "$@"
        ;;
    *)
        exec "$@"
        ;;
esac
