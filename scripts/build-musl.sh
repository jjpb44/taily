#!/usr/bin/env bash
# Static musl Linux build via podman (no host musl-gcc, no host toolchain).
#
#   scripts/build-musl.sh                 # headless binaries + full `taily` GUI attempt
#   scripts/build-musl.sh --headless-only # skip the winit/softbuffer `taily` build
#
# Builds:
#   target/x86_64-unknown-linux-musl/release/taily-hostd    (plain foreground daemon)
#   target/x86_64-unknown-linux-musl/release/taily-hostless (controller, no winit)
#   target/x86_64-unknown-linux-musl/release/taily          (GUI build, when winit builds)
#
# The builder image is cached in podman storage (`taily-musl-builder:3.21`);
# the crates.io registry cache lives in a named volume (`taily-musl-cargo`).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IMAGE="${TAILY_MUSL_IMAGE:-taily-musl-builder:3.21}"
CARGO_VOL="${TAILY_MUSL_CARGO_VOL:-taily-musl-cargo}"
TARGET="x86_64-unknown-linux-musl"

if ! podman image exists "$IMAGE"; then
  echo ">> building $IMAGE (once)"
  podman build -t "$IMAGE" -f "$ROOT/scripts/Containerfile.musl" "$ROOT/scripts"
fi

run() {
  podman run --rm \
    -v "$ROOT:/work" \
    -v "$CARGO_VOL:/usr/local/cargo/registry" \
    -w /work \
    "$IMAGE" "$@"
}

echo ">> headless musl build (x11 on, gui/winit off)"
run cargo build --release --target "$TARGET" -p taily-linux \
  --no-default-features --features x11

if [[ "${1:-}" == "--headless-only" ]]; then
  exit 0
fi

echo ">> full musl build of GUI binary 'taily' (winit + softbuffer)"
run cargo build --release --target "$TARGET" -p taily-linux \
  --features gui --bin taily

echo ">> done: still-verify target/$TARGET/release/{taily-hostd,taily-hostless,taily}"
