#!/bin/sh
# zig as the C compiler for ring (cc-rs adds a --target= zig doesn't know).
args=""
for a in "$@"; do
    case "$a" in --target=*) ;; *) args="$args '$(printf %s "$a" | sed "s/'/'\\\\''/g")'" ;; esac
done
eval exec zig cc -target aarch64-linux-musl $args
