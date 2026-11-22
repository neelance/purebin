#!/bin/sh
# Downloads the binaries this kernel (and programs/npm) embeds, checking
# pinned SHA-256s:
# - bin/node: the official Node.js build (nodejs.org, linux-arm64, glibc);
# - bin/npm.tar: npm, as shipped in the same tarball (lib/node_modules/npm),
#   re-packed as a plain ustar archive for sys::fs::ReadOnly::from_tar;
# - bin/lib/libatomic.so.1: from Fedora 44's libatomic package (Fedora
#   CoreOS, where the other libraries come from, doesn't ship it).
# Needs curl, tar with xz, and bsdtar (macOS's tar) to unpack the RPM.
set -e
cd "$(dirname "$0")/.."
V=v26.13.1
NODE_TAR=node-$V-linux-arm64.tar.xz
NODE_SHA=89e1853138db51e8b82d3e98ba9c0d3f2956a28e5e55ea1b7e12d25aae92d5dd
RPM=libatomic-16.2.1-3.fc44.aarch64.rpm
RPM_SHA=e75d85f53d7d02d732814bf8cd754877b695d9dacf35ed14119494ce7436002d
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

check() { echo "$2  $1" | shasum -a 256 -c - >/dev/null || { echo "checksum mismatch: $1"; exit 1; }; }

curl -fsSL -o "$tmp/$NODE_TAR" "https://nodejs.org/dist/$V/$NODE_TAR"
check "$tmp/$NODE_TAR" $NODE_SHA
tar -xJf "$tmp/$NODE_TAR" -C "$tmp" "node-$V-linux-arm64/bin/node" "node-$V-linux-arm64/lib/node_modules/npm"
mkdir -p bin/lib
mv "$tmp/node-$V-linux-arm64/bin/node" bin/node
# Paths relative to npm's directory (the archive is mounted there); no
# macOS metadata, which bsdtar would otherwise add.
COPYFILE_DISABLE=1 tar --format=ustar --no-xattrs --no-mac-metadata --uid 0 --gid 0 --uname root --gname root \
    -cf bin/npm.tar -C "$tmp/node-$V-linux-arm64/lib/node_modules/npm" .

curl -fsSL -o "$tmp/$RPM" "https://dl.fedoraproject.org/pub/fedora/linux/updates/44/Everything/aarch64/Packages/l/$RPM"
check "$tmp/$RPM" $RPM_SHA
mkdir "$tmp/rpm" && tar -xf "$tmp/$RPM" -C "$tmp/rpm"
cp "$tmp/rpm/usr/lib64/libatomic.so.1.2.0" bin/lib/libatomic.so.1
echo "bin/node, bin/npm.tar and bin/lib/libatomic.so.1 are in place"
