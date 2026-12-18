# syntax=docker/dockerfile:1
# Copyright AI-Catalog Contributors (https://github.com/Agent-Card/ai-catalog-explorer)
# Copyright AGNTCY Contributors (https://github.com/agntcy)
# SPDX-License-Identifier: Apache-2.0

# The build stage runs on the build machine's own architecture and
# cross-compiles for the target one. Emulating the other architecture would
# also work, but a Rust release build under QEMU takes many times longer.
#
# Keep this Rust version the same as rust-toolchain.toml.
FROM --platform=$BUILDPLATFORM docker.io/library/rust:1.95.0-slim-trixie@sha256:e14e87345b4d5964ddcc3491d27ee046a0f23820f340c3c1e24da6880141f7c0 AS build

ARG BUILDARCH
ARG TARGETARCH

# A C cross compiler and libc for the target, when it is not the build
# architecture. ring and aws-lc-sys compile C code for the target.
RUN set -eux; \
    case "$TARGETARCH" in \
      amd64) gnu=x86_64-linux-gnu; pkg=x86-64-linux-gnu; libc=amd64 ;; \
      arm64) gnu=aarch64-linux-gnu; pkg=aarch64-linux-gnu; libc=arm64 ;; \
      *) echo "unsupported TARGETARCH: $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    if [ "$BUILDARCH" != "$TARGETARCH" ]; then \
      apt-get update; \
      apt-get install -y --no-install-recommends "gcc-$pkg" "libc6-dev-$libc-cross"; \
      rm -rf /var/lib/apt/lists/*; \
    fi; \
    rustup target add "$(echo "$gnu" | sed 's/-linux-gnu$/-unknown-linux-gnu/')"; \
    mkdir -p /data

WORKDIR /src

# Only what the binary is built from. The pages, scripts and seed list are
# compiled into the binary.
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY static ./static
COPY data ./data

RUN --mount=type=cache,id=cargo-registry-$TARGETARCH,target=/usr/local/cargo/registry \
    --mount=type=cache,id=target-$TARGETARCH,target=/src/target \
    set -eux; \
    case "$TARGETARCH" in \
      amd64) gnu=x86_64-linux-gnu; triple=x86_64-unknown-linux-gnu ;; \
      arm64) gnu=aarch64-linux-gnu; triple=aarch64-unknown-linux-gnu ;; \
    esac; \
    env_triple="$(echo "$triple" | tr 'a-z-' 'A-Z_')"; \
    export "CARGO_TARGET_${env_triple}_LINKER=$gnu-gcc"; \
    export "CC_$(echo "$triple" | tr '-' '_')=$gnu-gcc"; \
    export "AR_$(echo "$triple" | tr '-' '_')=$gnu-ar"; \
    cargo build --release --locked --target "$triple"; \
    install -D -m 0755 "target/$triple/release/ai-catalog-explorer" /out/ai-catalog-explorer

# glibc, libgcc and CA certificates. The certificates are needed to fetch
# catalogs over https: TLS is verified against the system store.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd

LABEL org.opencontainers.image.source="https://github.com/agntcy/ai-catalog-explorer" \
      org.opencontainers.image.description="A small web app for the AI Catalog specification" \
      org.opencontainers.image.licenses="Apache-2.0"

COPY --from=build /out/ai-catalog-explorer /usr/local/bin/ai-catalog-explorer
# The index is written here. Mount a volume on /data to keep it across restarts.
COPY --from=build --chown=65532:65532 /data /data

# dirctl keeps its own state under $HOME. With --read-only, /data is the only
# place it can write.
ENV BIND=0.0.0.0:8080 \
    INDEX_FILE=/data/index.json \
    HOME=/data

WORKDIR /data
USER 65532:65532
EXPOSE 8080

ENTRYPOINT ["/usr/local/bin/ai-catalog-explorer"]
