# emfor with ExaBGP and BIRD, for tests/exabgp/run.sh: examples/exabgp/
# emfor-exabgp.sh as docs/manual/14-integrations.md, section "Anycast with
# ExaBGP", says. One image is both the router and the two hosts.
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
# Every workspace member must be present for cargo to load the workspace.
COPY tools tools
COPY clients/rust clients/rust
COPY tests/spike/probe tests/spike/probe
RUN cargo build --locked --bin emfor

FROM debian:bookworm
RUN apt-get update \
 && apt-get install -y --no-install-recommends bird2 exabgp python3-exabgp iproute2 curl python3 \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/debug/emfor /usr/local/bin/emfor
COPY examples/exabgp/emfor-exabgp.sh /usr/local/libexec/emfor-exabgp.sh
