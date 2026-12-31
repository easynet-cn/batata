# Batata — container image
#
# Build from the repository root:
#   podman build -f Containerfile -t batata:latest .
#   docker build -f Containerfile -t batata:latest .
#
# Multi-stage: compile with the full Rust toolchain, then ship a slim runtime
# image containing the binary, conf/ and the console UI.
#
# Build knobs:
#   --build-arg RUST_IMAGE=rust:<tag>-bookworm
#       Use another builder when your registry mirror has not synced the
#       default tag yet.
#   --build-arg APT_MIRROR=http://mirrors.tuna.tsinghua.edu.cn
#       Override the Debian apt mirror when deb.debian.org is slow or blocked.
#       Use an http:// mirror: the runtime slim stage has no ca-certificates
#       until after apt-get installs them.
#   --build-arg CARGO_PROFILE_RELEASE_LTO=fat
#       The workspace profile defaults to fat LTO; container builds default
#       to thin LTO so linking fits in a 16 GB Podman VM (the validated A/B
#       baseline uses thin LTO).
#   Place the built batata-ui SPA in ./console-ui/ before building (same
#       layout as the release tarball); the console serves it on port 8081.

# ---------------------------------------------------------------------------
# Stage 1 — build
# The server builds with the current stable Rust toolchain (1.101.0, matching
# the host and compat/nacos/yudao/Containerfile). 1.89 is only the MSRV of the
# four published SDK crates; it is NOT the server build floor.
# Bump the default tag together with the stable toolchain used in CI, but only
# after `podman pull rust:<tag>-bookworm` succeeds. A Rust release and the
# matching Docker Official Image are published days apart: 1.101.0 was pinned
# here on 2026-12-26 while library/rust pushed that tag on 2026-12-28/29 UTC,
# so any build in that window failed at FROM with "unable to pull image".
# ---------------------------------------------------------------------------
ARG RUST_IMAGE=rust:1.101.0-bookworm
FROM ${RUST_IMAGE} AS builder

ARG CARGO_PROFILE_RELEASE_LTO=thin
ENV CARGO_PROFILE_RELEASE_LTO=${CARGO_PROFILE_RELEASE_LTO}
ARG APT_MIRROR=http://deb.debian.org

# RocksDB (C++) needs a C/C++ toolchain, clang and cmake; the server-api and
# mesh build scripts compile checked-in .proto files via tonic-prost-build.
RUN sed -i "s#http://deb.debian.org#${APT_MIRROR}#g" /etc/apt/sources.list.d/debian.sources \
    && apt-get update && apt-get install -y --no-install-recommends \
        build-essential \
        clang \
        libclang-dev \
        cmake \
        pkg-config \
        protobuf-compiler \
        libprotobuf-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src

# Cache layer 1: manifests, protos and placeholder crate roots. This compiles
# third-party dependencies (including RocksDB C++) in a layer that survives
# ordinary source edits. Keep this list in sync with [workspace].members.
COPY Cargo.toml Cargo.lock ./
COPY proto/ proto/
COPY crates/batata-common/Cargo.toml crates/batata-common/
COPY crates/batata-api/Cargo.toml crates/batata-api/
COPY crates/batata-persistence/Cargo.toml crates/batata-persistence/
COPY crates/batata-auth/Cargo.toml crates/batata-auth/
COPY crates/batata-consistency/Cargo.toml crates/batata-consistency/
COPY crates/batata-core/Cargo.toml crates/batata-core/
COPY crates/batata-config/Cargo.toml crates/batata-config/
COPY crates/batata-naming/Cargo.toml crates/batata-naming/
COPY crates/batata-plugin/Cargo.toml crates/batata-plugin/
COPY crates/batata-plugin-consul/Cargo.toml crates/batata-plugin-consul/
COPY crates/batata-plugin-apollo/Cargo.toml crates/batata-plugin-apollo/
COPY crates/batata-plugin-cloud/Cargo.toml crates/batata-plugin-cloud/
COPY crates/batata-console/Cargo.toml crates/batata-console/
COPY crates/batata-server-common/Cargo.toml crates/batata-server-common/
COPY crates/batata-client/Cargo.toml crates/batata-client/
COPY crates/batata-mesh/Cargo.toml crates/batata-mesh/
COPY crates/batata-maintainer-client/Cargo.toml crates/batata-maintainer-client/
COPY crates/batata-ai/Cargo.toml crates/batata-ai/
COPY crates/batata-copilot/Cargo.toml crates/batata-copilot/
COPY crates/batata-consul-client/Cargo.toml crates/batata-consul-client/
COPY crates/batata-migration/Cargo.toml crates/batata-migration/
COPY crates/batata-visibility/Cargo.toml crates/batata-visibility/
COPY crates/batata-server/Cargo.toml crates/batata-server/
COPY crates/batata-server-api/Cargo.toml crates/batata-server-api/
COPY crates/batata-integration-tests/Cargo.toml crates/batata-integration-tests/
RUN set -eu; \
    for f in crates/*/Cargo.toml; do \
        d="${f%/Cargo.toml}"; \
        mkdir -p "${d}/src"; \
        : > "${d}/src/lib.rs"; \
        printf 'fn main() {}\n' > "${d}/src/main.rs"; \
    done; \
    # Cargo validates explicit [[bench]]/[[test]]/[[example]] paths at manifest
    # parse time; create empty placeholders for them too.
    awk 'FNR==1{if(s!=""&&n!="")print d"|"s"|"n;s="";n="";d=FILENAME;sub(/\/Cargo\.toml$/,"",d)} /^\[\[(bench|test|example)\]\]/{if(s!=""&&n!="")print d"|"s"|"n;s=$0;n="";next} /^\[/{if(s!=""&&n!="")print d"|"s"|"n;s="";n=""} s!=""&&/^name[[:space:]]*=/{split($0,kv,"=");gsub(/[[:space:]"]/,"",kv[2]);n=kv[2]} END{if(s!=""&&n!="")print d"|"s"|"n}' crates/*/Cargo.toml | while IFS='|' read -r dir section name; do \
        case "$section" in \
            '[[bench]]') subdir=benches ;; \
            '[[test]]') subdir=tests ;; \
            '[[example]]') subdir=examples ;; \
        esac; \
        mkdir -p "${dir}/${subdir}"; \
        : > "${dir}/${subdir}/${name}.rs"; \
    done; \
    cargo build --release -p batata-server

# Cache layer 2: real sources; only workspace crates recompile.
RUN find crates -mindepth 2 -maxdepth 2 -type d \
        \( -name src -o -name benches -o -name tests -o -name examples \) \
        -exec rm -rf {} +
COPY crates/ crates/
# COPY preserves host mtimes, which can be older than the placeholder build;
# touch workspace sources so Cargo does not reuse the empty placeholder rlibs
# (third-party registry crates stay untouched and keep their cached builds).
RUN find crates -type f -name '*.rs' -exec touch {} + \
    && cargo build --release -p batata-server

# ---------------------------------------------------------------------------
# Stage 2 — runtime
# ---------------------------------------------------------------------------
FROM debian:bookworm-slim

ARG APT_MIRROR=http://deb.debian.org

# curl is required by the compose healthchecks.
RUN sed -i "s#http://deb.debian.org#${APT_MIRROR}#g" /etc/apt/sources.list.d/debian.sources \
    && apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

COPY --from=builder /src/target/release/batata-server /app/bin/batata-server
COPY conf/ /app/conf/
# console.ui.dir defaults to 'console-ui' relative to WORKDIR (/app).
COPY console-ui/ /app/console-ui/

ENV RUST_LOG=info

# 8848 SDK HTTP | 8081 Console | 8080 Apollo | 9848 SDK gRPC
# 9849 Cluster gRPC | 8500 Consul | 9080 MCP registry
EXPOSE 8848 8081 8080 9848 9849 8500 9080

ENTRYPOINT ["/app/bin/batata-server"]
