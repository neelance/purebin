#!/bin/sh
# Builds bin/sockets from sockets.c as a static AArch64 Linux binary (musl)
# using zig, then strips debug info. Needs zig and rustc on PATH.
set -e
cd "$(dirname "$0")"
OUT="${1:-../bin/sockets}"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
zig cc -target aarch64-linux-musl -static -O2 -o "$OUT" sockets.c
"$BIN/llvm-objcopy" --strip-debug "$OUT"
