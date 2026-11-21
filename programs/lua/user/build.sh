#!/bin/sh
# Builds bin/lua: the Lua 5.4.7 interpreter as a static AArch64 Linux binary
# (musl via zig). Downloads the source from lua.org and checks its SHA-256.
# Needs curl, zig and rustc on PATH.
set -e
cd "$(dirname "$0")"
VERSION=5.4.7
SHA256=9fbf5e28ef86c69858f6d3d34eccc32e911c1a28b4120ff3e84aaa70cfbf1e30
OUT="${1:-../bin/lua}"
case "$OUT" in /*) ;; *) OUT="$(pwd)/$OUT" ;; esac
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

curl -sSfL "https://www.lua.org/ftp/lua-$VERSION.tar.gz" -o "$WORK/lua.tar.gz"
echo "$SHA256  $WORK/lua.tar.gz" | shasum -a 256 -c - >/dev/null
tar -xzf "$WORK/lua.tar.gz" -C "$WORK"
SRC="$WORK/lua-$VERSION/src"

# All library sources plus the standalone interpreter (lua.c); not the compiler (luac.c).
# LUA_USE_POSIX: POSIX features without dlopen or readline.
zig cc -target aarch64-linux-musl -static -O2 -DLUA_USE_POSIX \
    -o "$OUT" $(ls "$SRC"/*.c | grep -v '/luac\.c$') -lm

BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
"$BIN/llvm-objcopy" --strip-debug "$OUT"
