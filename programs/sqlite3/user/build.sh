#!/bin/sh
# Builds bin/sqlite3: the SQLite 3.54.1 command-line shell as a static AArch64
# Linux binary (musl via zig). Downloads the amalgamation from sqlite.org and
# checks its SHA3-256 (as published on sqlite.org/download.html).
# Needs curl, unzip, python3, zig and rustc on PATH.
set -e
cd "$(dirname "$0")"
ZIP=sqlite-amalgamation-3540100.zip
URL="https://www.sqlite.org/2026/$ZIP"
SHA3=92281c86e2957f9b9305890f9ac04204caa7b677cc868dc326d942689df28e30
OUT="${1:-../bin/sqlite3}"
case "$OUT" in /*) ;; *) OUT="$(pwd)/$OUT" ;; esac
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

curl -sSfL "$URL" -o "$WORK/$ZIP"
GOT=$(python3 -I -c "import hashlib,sys; print(hashlib.sha3_256(open(sys.argv[1],'rb').read()).hexdigest())" "$WORK/$ZIP")
[ "$GOT" = "$SHA3" ] || { echo "SHA3-256 mismatch: $GOT" >&2; exit 1; }
unzip -q "$WORK/$ZIP" -d "$WORK"
SRC="$WORK/${ZIP%.zip}"

# No threads and no extension loading: the kernel has neither.
zig cc -target aarch64-linux-musl -static -O2 \
    -DSQLITE_THREADSAFE=0 -DSQLITE_OMIT_LOAD_EXTENSION \
    -o "$OUT" "$SRC/shell.c" "$SRC/sqlite3.c" -lm

BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
"$BIN/llvm-objcopy" --strip-debug "$OUT"
