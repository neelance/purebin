#!/bin/sh
# Builds bin/cache-proxy: the action cache's proxy to a remote cache (a
# static AArch64 Linux binary, Rust std + musl), linked with Rust's
# bundled lld. Needs the aarch64-unknown-linux-musl target.
set -e
cd "$(dirname "$0")"
cargo build --release --quiet
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
"$BIN/llvm-objcopy" --strip-all target/aarch64-unknown-linux-musl/release/cache-proxy "${1:-../bin/cache-proxy}"
