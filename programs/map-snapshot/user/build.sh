#!/bin/sh
# Builds bin/reader from reader.c as a static AArch64 Linux binary (musl)
# using zig, then strips debug info but keeps symbols. Needs zig and rustc
# on PATH. bin/gen is programs/codegen's.
set -e
cd "$(dirname "$0")"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
zig cc -target aarch64-linux-musl -static -O2 -o ../bin/reader reader.c
"$BIN/llvm-objcopy" --strip-debug ../bin/reader
