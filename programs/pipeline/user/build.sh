#!/bin/sh
# Builds bin/wc from wc.c as a static AArch64 Linux binary (musl) using zig,
# then strips debug info. Needs zig and rustc on PATH. (bin/lua is a link to
# programs/lua's binary.)
set -e
cd "$(dirname "$0")"
OUT="${1:-../bin/wc}"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
zig cc -target aarch64-linux-musl -static -O2 -o "$OUT" wc.c
"$BIN/llvm-objcopy" --strip-debug "$OUT"
