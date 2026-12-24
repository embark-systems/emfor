#!/bin/sh
# Usage: tools/docker-fuzz.sh [seconds per target]   (default 600)
# RELEASING.md step 5 in a Debian container: every fuzz target of fuzz/ for
# the given time, one after the other, on nightly with cargo-fuzz 0.13.2 (the
# version of .github/workflows/fuzz.yml). Named volumes keep the toolchain,
# cargo-fuzz and the build between runs; fuzz/corpus is on the host and is
# not committed. Ends 0 only when every target ended with "Done N runs" and
# fuzz/artifacts/ has no files (empty directories created by cargo-fuzz are not
# crashes).
set -eu
secs="${1:-600}"
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
exec docker run --rm -v "$root":/src -w /src/fuzz \
  -v emfor-fuzz-cargo:/usr/local/cargo/registry \
  -v emfor-fuzz-rustup:/usr/local/rustup \
  -v emfor-fuzz-cargobin:/usr/local/cargo/bin \
  -v emfor-fuzz-target:/src/fuzz/target \
  -e SECS="$secs" rust:1-bookworm sh -c '
    set -eu
    rustup toolchain install nightly --profile minimal >/dev/null
    command -v cargo-fuzz >/dev/null || cargo install cargo-fuzz --locked --version 0.13.2
    mkdir -p corpus/plugins corpus/peers corpus/dns corpus/store_pages
    failed=0
    run() {
      t=$1; shift
      log=$(mktemp)
      if cargo +nightly fuzz run -O "$t" "$@" -max_total_time="$SECS" >"$log" 2>&1; then
        tail -3 "$log"
        if ! grep -q "Done [0-9][0-9]* runs" "$log"; then
          echo "ERROR: $t did not finish with Done N runs" >&2
          failed=1
        fi
      else
        tail -200 "$log" >&2
        echo "ERROR: $t failed" >&2
        failed=1
      fi
      rm -f "$log"
    }
    run plugins corpus/plugins seeds/plugins -- -len_control=0
    run peers corpus/peers seeds/peers --
    run dns corpus/dns seeds/dns --
    run store_pages corpus/store_pages seeds/store_pages -- -len_control=0
    for t in metrics plugin_line config; do run "$t" --; done
    if [ -d artifacts ] && [ -n "$(find artifacts -type f 2>/dev/null)" ]; then
      echo "ERROR: crash artifacts found:" >&2
      find artifacts -type f >&2
      failed=1
    fi
    test "$failed" -eq 0 && echo "all targets passed with no artifacts"'
