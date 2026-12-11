# syntax=docker/dockerfile:1
# Dev/CI image: the pinned toolchain plus cargo-deny. Not needed by users — they install the static binary.
ARG RUST_VERSION=1.100.1

FROM rust:${RUST_VERSION}-trixie AS dev
ARG CARGO_DENY_VERSION=0.18
RUN rustup component add rustfmt clippy \
 && cargo install --locked "cargo-deny@^${CARGO_DENY_VERSION}" \
 && rm -rf /usr/local/cargo/registry
WORKDIR /work
# Keep container build output away from a host-native ./target.
ENV CARGO_TARGET_DIR=/work/target/docker

# Optional "fully contained" mode (ADR 0003): editors can launch
#   docker run -i --rm -v "$PWD":/work agent-smith acp
FROM dev AS build
COPY . /src
WORKDIR /src
RUN cargo build --release --locked -p smith-cli \
 && cp /work/target/docker/release/smith /usr/local/bin/smith

FROM debian:trixie-slim AS runtime
# CA certificates: the TLS stack reads the OS trust store and refuses to start without one.
# git: used by `/diff` in the TUI and by workspace tooling.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates git \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home --uid 10001 smith
COPY --from=build /usr/local/bin/smith /usr/local/bin/smith
USER smith
WORKDIR /work
ENTRYPOINT ["smith"]
