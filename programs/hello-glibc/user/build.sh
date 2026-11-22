#!/bin/sh
# Builds bin/hello-glibc from hello.c as a dynamically linked AArch64 Linux
# binary (glibc) using zig, which links against glibc 2.28 stubs, so the
# binary runs with any newer glibc. Strips debug info but keeps symbols.
# The libraries it loads at run time (bin/lib/) come from a real Linux
# system; see NOTES.md. Needs zig and rustc on PATH.
set -e
cd "$(dirname "$0")"
OUT="${1:-../bin/hello-glibc}"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
zig cc -target aarch64-linux-gnu.2.28 -O2 -o "$OUT" hello.c -lm -ldl
"$BIN/llvm-objcopy" --strip-debug "$OUT"
