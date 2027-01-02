#!/usr/bin/env bash
# Build the Rust SDK scenario driver image and refresh the shared Go SDK
# scenario image (with TIMING lines) and Consul recording proxy.
#
# The Rust binary is compiled offline for Linux inside the pinned Rust image
# with the host cargo registry mounted, then wrapped in a minimal runtime
# image. This avoids network access and the macOS/host-vs-container ABI gap.
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
ASSETS="$REPO/compat/consul/rust-sdk-ab"
BUILD_ROOT="$REPO/data/compat-consul-rust-sdk-ab-build"
RUST_IMAGE="${RUST_IMAGE:-docker.io/library/rust:1.101.0-bookworm}"
RUST_RUNNER_IMAGE="${RUST_RUNNER_IMAGE:-batata-consul-rust-sdk-ab:local}"
CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"

echo "=== refreshing shared consul proxy + Go SDK state runner ==="
bash "$REPO/compat/consul/sdk-diff/scripts/build_images.sh"

echo "=== compiling Linux Rust SDK scenario driver (offline) ==="
mkdir -p "$BUILD_ROOT"
# Repo .cargo/config.toml pins target-dir = "target"; override it into the
# build root so Linux artifacts never collide with the host workspace target.
podman run --rm --init --network=none \
  -v "$CARGO_HOME/registry:/root/.cargo/registry" \
  -v "$CARGO_HOME/config.toml:/root/.cargo/config.toml:ro" \
  -v "$REPO:/repo" \
  -v "$BUILD_ROOT:/work/cache" \
  -e CARGO_HOME=/root/.cargo \
  -e CARGO_TARGET_DIR=/work/cache/target \
  -e CARGO_NET_OFFLINE=true \
  -e CARGO_PROFILE_RELEASE_LTO=thin \
  -w /repo/compat/consul/rust-sdk-ab/driver \
  "$RUST_IMAGE" cargo build --release --offline

SCTX="$(mktemp -d "$BUILD_ROOT/runtime.XXXXXX")"
cp "$BUILD_ROOT/target/release/batata-consul-rust-sdk-driver" "$SCTX/"
cp "$ASSETS/Containerfile" "$SCTX/"
echo "=== building ${RUST_RUNNER_IMAGE} ==="
podman build -f "$SCTX/Containerfile" -t "$RUST_RUNNER_IMAGE" "$SCTX"
echo "=== images ready: ${RUST_RUNNER_IMAGE} ==="
