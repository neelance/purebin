#!/bin/sh
# Downloads tools/curl/curl: curl for the kernels' fetcher (a static
# AArch64 Linux binary, musl, with OpenSSL and an embedded CA bundle) from
# stunnel/static-curl's GitHub release, pinned by SHA-256 (the archive's and
# the binary's). Does nothing if the right binary is already there.
# `cargo xtask` runs it before building a kernel when the file is missing.
set -e
cd "$(dirname "$0")"
VERSION=8.23.0-1
ARCHIVE=curl-linux-aarch64-musl-$VERSION.tar.xz
URL=https://github.com/stunnel/static-curl/releases/download/$VERSION/$ARCHIVE
ARCHIVE_SHA256=e20f26e5b87c1883608f286f86bdabf39d3b8556e8a8e75dfe205e14bd206199
CURL_SHA256=3a7c6818343f1b5184047bb484cb3cff7d5ede35a2713a6ef61030b422d8d6fc

if [ -f curl ] && echo "$CURL_SHA256  curl" | shasum -a 256 -c --status; then
    exit 0
fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
echo "downloading $URL" >&2
curl -fsSL -o "$tmp/$ARCHIVE" "$URL"
if ! echo "$ARCHIVE_SHA256  $tmp/$ARCHIVE" | shasum -a 256 -c --status; then
    echo "tools/curl/fetch.sh: $ARCHIVE doesn't have the pinned SHA-256" >&2
    exit 1
fi
mkdir "$tmp/x"
tar -xJf "$tmp/$ARCHIVE" -C "$tmp/x" curl
if ! echo "$CURL_SHA256  $tmp/x/curl" | shasum -a 256 -c --status; then
    echo "tools/curl/fetch.sh: curl in $ARCHIVE doesn't have the pinned SHA-256" >&2
    exit 1
fi
mv "$tmp/x/curl" curl
chmod +x curl
