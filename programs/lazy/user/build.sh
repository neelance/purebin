#!/bin/sh
# Builds bin/<name> from each <name>.c here as a static AArch64 Linux
# binary (musl) using zig, then strips debug info but keeps symbols.
# Needs zig and rustc on PATH. (Can't run on macOS: it makes raw Linux syscalls.)
set -e
cd "$(dirname "$0")"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
for c in *.c; do
    out="../bin/${c%.c}"
    zig cc -target aarch64-linux-musl -static -O2 -o "$out" "$c"
    "$BIN/llvm-objcopy" --strip-debug "$out"
done
