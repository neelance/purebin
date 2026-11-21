#!/bin/sh
# Builds bin/hello from hello.S with Apple clang (assembler) and Rust's rust-lld (linker).
set -e
cd "$(dirname "$0")"
LLD="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/rust-lld"
clang -target aarch64-linux-gnu -c hello.S -o hello.o
"$LLD" -flavor gnu -static -o "${1:-../bin/hello}" hello.o
rm hello.o
