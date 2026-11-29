#!/bin/sh
# Builds hashfiles: a static AArch64 Linux binary (Rust std + musl), linked
# with Rust's bundled lld, debug info stripped. Needs the
# aarch64-unknown-linux-musl Rust target.
set -e
cd "$(dirname "$0")"
OUT="${1:-../bin/hashfiles}"
cargo build --release --quiet
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
"$BIN/llvm-objcopy" --strip-debug target/aarch64-unknown-linux-musl/release/hashfiles "$OUT"
