#!/bin/sh
# Builds bin/bench from bench.c as a static AArch64 Linux binary (musl via zig),
# keeping symbols but stripping debug info. Needs zig and rustc on PATH.
set -e
cd "$(dirname "$0")"
OUT="${1:-../bin/bench}"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
zig cc -target aarch64-linux-musl -static -O2 -o "$OUT" bench.c
"$BIN/llvm-objcopy" --strip-debug "$OUT"
