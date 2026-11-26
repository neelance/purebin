#!/bin/sh
# Builds bin/dashboard and bin/files: the dashboard and file tree
# programs (static AArch64 Linux binaries, Rust std + musl), linked with
# Rust's bundled lld. Needs the aarch64-unknown-linux-musl target.
set -e
cd "$(dirname "$0")"
cargo build --release --quiet
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
for p in dashboard files; do
    "$BIN/llvm-objcopy" --strip-all "target/aarch64-unknown-linux-musl/release/$p" "../bin/$p"
done
