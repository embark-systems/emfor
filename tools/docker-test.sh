#!/bin/sh
# Run a command in the Debian test image (the routine gate of RELEASING.md):
#   tools/docker-test.sh 'cargo test --workspace --all-features'
# With no argument it runs the whole gate: fmt, clippy and the tests. The
# gate runs the same tests as cargo test, but the test binaries at the same
# time (tools/parallel-test.py); EMFOR_TEST_JOBS=1 runs one at a time.
# Debug builds here keep only line numbers (line-tables-only): backtraces
# still name file and line, and builds are faster and smaller.
# The image is built from tests/clients (images get pruned: the script
# builds it when it is missing). The named volumes keep the cargo registry and
# the build output between runs.
set -eu
cd "$(dirname "$0")/.."
docker image inspect emfor-clients-test >/dev/null 2>&1 \
    || docker build -q -t emfor-clients-test tests/clients
cmd=${1:-'cargo fmt --check && cargo clippy --workspace --all-targets --all-features -- -D warnings && python3 tools/parallel-test.py && cargo test -p emfor-client --doc'}
exec docker run --rm -v "$PWD":/src -w /src \
    -v emfor-clients-cargo:/usr/local/cargo/registry \
    -v emfor-clients-target:/src/target \
    -v emfor-clients-gocache:/root/.cache/go-build \
    -e CARGO_PROFILE_DEV_DEBUG=line-tables-only -e EMFOR_TEST_JOBS \
    emfor-clients-test sh -c "{ cargo clippy -V && rustfmt -V; } >/dev/null 2>&1 \
    || rustup component add clippy rustfmt >/dev/null 2>&1; $cmd"
