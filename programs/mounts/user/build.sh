#!/bin/sh
# Builds bin/mounts from mounts.c as a static AArch64 Linux binary (musl)
# using zig, then strips debug info. Needs zig and rustc on PATH.
set -e
cd "$(dirname "$0")"
OUT="${1:-../bin/mounts}"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
zig cc -target aarch64-linux-musl -static -O2 -o "$OUT" mounts.c
"$BIN/llvm-objcopy" --strip-debug "$OUT"
