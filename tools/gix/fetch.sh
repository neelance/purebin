#!/bin/sh
# Downloads what sys::git's fetcher runs with, each pinned by SHA-256, and
# does nothing for a file that's already right:
# - tools/gix/gix: gitoxide's `gix` (a static AArch64 Linux binary, musl,
#   pure Rust: reqwest + rustls) from GitoxideLabs/gitoxide's GitHub release
#   (the archive's and the binary's hash);
# - tools/gix/cacert.pem: Mozilla's CA certificates as curl.se extracts
#   them (rustls in gix reads the system's bundle; sys::git gives it this).
# `cargo xtask` runs it before building a kernel when a file is missing.
set -e
cd "$(dirname "$0")"
VERSION=v0.61.0
ARCHIVE=gitoxide-max-pure-$VERSION-aarch64-unknown-linux-musl.tar.gz
URL=https://github.com/GitoxideLabs/gitoxide/releases/download/$VERSION/$ARCHIVE
ARCHIVE_SHA256=f5f5e84f3173601316ce6098377db576203a49669ae0f04879829e793a4d579b
GIX_SHA256=ff476c32a50f3f6a50da40dec32cf8953b9db04f52a55553bcc902b4a1a62733
CA_URL=https://curl.se/ca/cacert-2026-11-05.pem
CA_SHA256=427c064216761a1e72a8b30f0d954d08cb6e4435a82091fb865afd20c8497285

ok() { [ -f "$2" ] && echo "$1  $2" | shasum -a 256 -c --status; }
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

if ! ok "$GIX_SHA256" gix; then
    echo "downloading $URL" >&2
    curl -fsSL -o "$tmp/$ARCHIVE" "$URL"
    if ! ok "$ARCHIVE_SHA256" "$tmp/$ARCHIVE"; then
        echo "tools/gix/fetch.sh: $ARCHIVE doesn't have the pinned SHA-256" >&2
        exit 1
    fi
    mkdir "$tmp/x"
    tar -xzf "$tmp/$ARCHIVE" -C "$tmp/x"
    if ! ok "$GIX_SHA256" "$tmp/x/${ARCHIVE%.tar.gz}/gix"; then
        echo "tools/gix/fetch.sh: gix in $ARCHIVE doesn't have the pinned SHA-256" >&2
        exit 1
    fi
    mv "$tmp/x/${ARCHIVE%.tar.gz}/gix" gix
    chmod +x gix
fi

if ! ok "$CA_SHA256" cacert.pem; then
    echo "downloading $CA_URL" >&2
    curl -fsSL -o "$tmp/cacert.pem" "$CA_URL"
    if ! ok "$CA_SHA256" "$tmp/cacert.pem"; then
        echo "tools/gix/fetch.sh: $CA_URL doesn't have the pinned SHA-256" >&2
        exit 1
    fi
    mv "$tmp/cacert.pem" cacert.pem
fi
