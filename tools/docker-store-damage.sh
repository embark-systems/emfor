#!/bin/sh
# Usage: tools/docker-store-damage.sh [services] [backends per service]
# Builds the daemon in release mode in a Debian container and runs
# tools/store-damage-test.py against it: one damaged data page at a time,
# four kinds of damage, and the start time with an intact store. Ends 0 only
# when no trial ended the daemon with a signal. Named volumes keep the
# toolchain and the build between runs; nothing is installed on the host.
# EMFOR_KEEP=<dir> saves each store that ended the daemon there.
# EMFOR_ONLY_TIMING=1 skips the damage trials and only times the start.
# EMFOR_BASELINE=<git ref> measures that ref's binary instead of the working
# tree (for the start time before a change).
set -eu
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
ref="${EMFOR_BASELINE:-}"
exec docker run --rm -v "$root":/src:ro -w /work \
  -v emfor-damage-cargo:/usr/local/cargo/registry \
  -v emfor-damage-target:/target \
  -e CARGO_TARGET_DIR=/target -e BASELINE="$ref" -v "${EMFOR_KEEP:-/dev/null}":/keep-target -e EMFOR_KEEP="${EMFOR_KEEP:+/keep-target}" -e EMFOR_ONLY_TIMING="${EMFOR_ONLY_TIMING:-}" -e ARGS="${1:-150} ${2:-2}" \
  rust:1-bookworm sh -c '
    set -eu
    git config --global --add safe.directory /src
    rm -rf /work/src && mkdir -p /work/src
    # -m: the files get the time of now. Cargo compares only times, and with
    # the times of the source it takes the binary of an earlier run for this
    # one when the source is older than that build: with EMFOR_BASELINE, or
    # when a file was changed while that build ran.
    if [ -n "$BASELINE" ]; then
      git -C /src archive "$BASELINE" | tar -x -m -C /work/src
    else
      tar -C /src --exclude=./target --exclude=./.git -c . | tar -x -m -C /work/src
    fi
    cd /work/src && cargo build --release -p emfor-daemon 2>&1 | tail -2
    cp /src/tools/store-damage-test.py /work/t.py
    EMFOR_EXE=/target/release/emfor python3 /work/t.py $ARGS'
