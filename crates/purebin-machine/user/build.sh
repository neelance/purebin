#!/bin/sh
# Builds bin/vdso.so.$PUREBIN_ARCH, the vDSO the kernel embeds: src/lib.rs as a static
# library, linked here rather than by rustc, whose own version script
# can't give the symbols a version. vdso.lds lays it out as Linux's (one
# segment); vdso.$PUREBIN_ARCH.map versions and exports what it has; both
# hash tables, since musl reads DT_HASH. No relocations: nothing applies
# them (-Bsymbolic binds its references to its own symbols, and the
# check below fails the build if any is left).
set -e
cd "$(dirname "$0")"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
cargo build --release --quiet --target "$PUREBIN_TARGET"
EXPORTS=$(sed -n 's/^        \([_a-z0-9]*\);$/-u \1/p' "vdso.$PUREBIN_ARCH.map")
"$BIN/rust-lld" -flavor gnu -shared -nostdlib --no-undefined --gc-sections -Bsymbolic \
    --eh-frame-hdr --hash-style=both -soname=linux-vdso.so.1 -z max-page-size=4096 \
    -T vdso.lds --version-script="vdso.$PUREBIN_ARCH.map" $EXPORTS \
    "target/$PUREBIN_TARGET/release/libvdso.a" -o target/vdso.so
SECTIONS=$("$BIN/llvm-objdump" --section-headers target/vdso.so)
if echo "$SECTIONS" | grep -qE ' \.rela?\.'; then
    echo "the vDSO has relocations, which nothing applies:" >&2
    echo "$SECTIONS" >&2
    exit 1
fi
"$BIN/llvm-objcopy" --strip-all target/vdso.so "../bin/vdso.so.$PUREBIN_ARCH"
