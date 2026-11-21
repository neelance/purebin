#!/bin/sh
# Builds bin/hello from hello.c as a static AArch64 Linux binary (musl) using zig,
# then strips debug info (musl's is ~1.4 MB) but keeps symbols for crash lookups.
# Needs zig and rustc on PATH.
set -e
cd "$(dirname "$0")"
OUT="${1:-../bin/hello}"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
zig cc -target aarch64-linux-musl -static -O2 -o "$OUT" hello.c
"$BIN/llvm-objcopy" --strip-debug "$OUT"
