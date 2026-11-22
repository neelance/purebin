#!/bin/sh
# Builds gostuff as a static Linux/arm64 binary (Go needs no C toolchain
# with CGO_ENABLED=0). Symbols are kept for crash reports.
set -e
cd "$(dirname "$0")"
CGO_ENABLED=0 GOOS=linux GOARCH=arm64 go build -trimpath -o "${1:-gostuff}" .
