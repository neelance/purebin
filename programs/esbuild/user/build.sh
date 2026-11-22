#!/bin/sh
# Builds esbuild as a static Linux/arm64 binary from source (Go module proxy;
# version pinned below). -ldflags=-w drops DWARF but keeps symbols for crash reports.
set -e
cd "$(dirname "$0")"
VERSION="${ESBUILD_VERSION:-v0.28.2}"
OUT="${1:-../bin/esbuild}"
case "$OUT" in /*) ;; *) OUT="$(pwd)/$OUT" ;; esac
mkdir -p "$(dirname "$OUT")"
CGO_ENABLED=0 GOOS=linux GOARCH=arm64 GOBIN= go install -trimpath -ldflags=-w "github.com/evanw/esbuild/cmd/esbuild@$VERSION" 2>&1
cp "$(go env GOPATH)/bin/linux_arm64/esbuild" "$OUT"
