#!/bin/sh
# Builds bin/gen from gen.c as a static AArch64 Linux binary (musl) using
# zig, then strips debug info but keeps symbols. Needs zig and rustc on PATH.
set -e
cd "$(dirname "$0")"
OUT="${1:-../bin/gen}"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
zig cc -target aarch64-linux-musl -static -O2 -o "$OUT" gen.c
"$BIN/llvm-objcopy" --strip-debug "$OUT"
