#!/usr/bin/env bash
# Cross-compile a static aarch64 binary for the Raspberry Pi Zero 2 W inside Docker, so the
# host needs no cross toolchain. Output: dist/climed
set -euo pipefail

cd "$(dirname "$0")/.."

TARGET=aarch64-unknown-linux-musl
# Rust + aarch64 musl cross gcc (needed for aws-lc-sys, the TLS crypto used by tailscale-rs).
IMAGE=ghcr.io/rust-cross/rust-musl-cross:aarch64-musl

docker run --rm \
  -v "$PWD":/src \
  -v climed-cargo-registry:/root/.cargo/registry \
  -v climed-cargo-git:/root/.cargo/git \
  -w /src \
  "$IMAGE" \
  cargo build --release --locked --target "$TARGET"

mkdir -p dist
cp "target/$TARGET/release/climed" dist/climed
file dist/climed 2>/dev/null || true
ls -lh dist/climed
