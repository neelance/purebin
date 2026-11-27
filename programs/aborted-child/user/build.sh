#!/bin/sh
# Builds bin/parent and bin/writer from parent.c and writer.c as static
# AArch64 Linux binaries (musl) using zig, then strips debug info but keeps
# symbols. Needs zig and rustc on PATH.
set -e
cd "$(dirname "$0")"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
for p in parent writer; do
    zig cc -target aarch64-linux-musl -static -O2 -o "../bin/$p" "$p.c"
    "$BIN/llvm-objcopy" --strip-debug "../bin/$p"
done
