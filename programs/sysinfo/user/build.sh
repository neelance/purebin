#!/bin/sh
# Builds bin/sysinfo from sysinfo.c as a static AArch64 Linux binary (musl via zig),
# keeping symbols but stripping debug info. Needs zig and rustc on PATH.
set -e
cd "$(dirname "$0")"
OUT="${1:-../bin/sysinfo}"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
zig cc -target aarch64-linux-musl -static -O2 -o "$OUT" sysinfo.c
"$BIN/llvm-objcopy" --strip-debug "$OUT"
