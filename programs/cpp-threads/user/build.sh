#!/bin/sh
# Builds bin/cpp-threads from threads.cpp: a dynamically linked AArch64
# Linux binary against glibc 2.28 stubs (runs with any newer glibc), using
# zig. zig links LLVM's libc++ statically, so the shared libraries it needs
# are glibc's (libc, libpthread, libm). Strips debug info, keeps symbols.
# Needs zig and rustc on PATH.
set -e
cd "$(dirname "$0")"
OUT="${1:-../bin/cpp-threads}"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
zig c++ -target aarch64-linux-gnu.2.28 -O2 -pthread -o "$OUT" threads.cpp
"$BIN/llvm-objcopy" --strip-debug "$OUT"
