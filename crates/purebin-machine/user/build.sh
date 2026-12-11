#!/bin/sh
# Builds bin/vdso.so.$PUREBIN_ARCH, the vDSO the kernel embeds: src/lib.rs as a static
# library, linked here rather than by rustc, whose own version script
# can't give the symbols a version. vdso.lds lays it out as Linux's (one
# segment); vdso.map versions and exports the functions; both hash tables,
# since musl reads DT_HASH. No relocations: nothing applies them.
set -e
cd "$(dirname "$0")"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
cargo build --release --quiet --target "$PUREBIN_TARGET"
"$BIN/rust-lld" -flavor gnu -shared -nostdlib --no-undefined --gc-sections \
    --eh-frame-hdr --hash-style=both -soname=linux-vdso.so.1 -z max-page-size=4096 \
    -T vdso.lds --version-script=vdso.map \
    -u __kernel_clock_gettime -u __kernel_clock_getres -u __kernel_rt_sigreturn \
    "target/$PUREBIN_TARGET/release/libvdso.a" -o target/vdso.so
"$BIN/llvm-objcopy" --strip-all target/vdso.so "../bin/vdso.so.$PUREBIN_ARCH"
