#!/bin/sh
# Builds bin/slowcopy from slowcopy.c as a static AArch64 Linux binary (musl)
# using zig, then strips debug info but keeps symbols.
# Needs zig and rustc on PATH. (Can't run on macOS: it makes raw Linux syscalls.)
set -e
cd "$(dirname "$0")"
OUT="${1:-../bin/slowcopy}"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
zig cc -target aarch64-linux-musl -static -O2 -o "$OUT" slowcopy.c
"$BIN/llvm-objcopy" --strip-debug "$OUT"
