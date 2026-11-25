# npm-install

Kernel for `npm install --offline`: npm 11.20.0 on Node v26.13.1 installs
a small project's dependencies from an embedded npm cache, and the
resulting `node_modules` tree is compared with Linux's, file by file.

- The project (`files/package.json`, `files/package-lock.json`):
  `is-odd@3.0.1` (which depends on `is-number@6.0.0`) and `semver@7.6.3`
  (which has a `bin`, so npm makes `node_modules/.bin/semver` a symbolic
  link).
- The cache: made by the kernel from the lockfile (`purebin_npm`, through
  `node.npm_packages` in `dist.rs`): each package `package-lock.json` pins comes from
  the host cache, or is downloaded from registry.npmjs.org by a
  restricted fetcher (curl from the Nix store) and checked against its
  `integrity` (SHA-512). The kernel lays them out as npm's `_cacache`
  (tarballs under `content-v2`, one minimal index entry per URL),
  mounted read-only at `/cache`. npm needs nothing else offline: no
  registry metadata while the lockfile is complete (checked: the cache
  this test embedded before, an online install's, worked with only the
  tarballs and entries without response headers).
- npm runs with `--prefix /proj --cache /cache --logs-dir /tmp/npm-logs
  --no-audit --no-fund --silent` (silent: its summary line has a duration).
- `files.export_tree("/proj/node_modules")` sends every file and a listing
  of the tree (types, sizes, link targets); `expected_files/` holds Linux's
  files and the same listing made with `find` (command in
  `crates/purebin-posix/src/fs.rs`, `Files::export_tree`), plus
  `package-lock.json`, which must stay unchanged.

On Linux (a clean directory with the same `package.json` and
`package-lock.json`, the same cache, Node and npm):

```bash
node --single-threaded npm/bin/npm-cli.js install --offline --cache <cache> --no-audit --no-fund --silent
```

gave the same tree twice in a row. purebin matches it: 63 files, ~28,000
syscalls, ~6 s emulated, under 1 s with `--accel`, 208 MiB of RAM.

## Shortcuts taken

All of `programs/npm`'s, plus:

- `fchmodat` does nothing: npm marks `semver/bin/semver.js` executable;
  modes aren't kept (and the comparison is of contents and types).
- `umask` is kept and returned, but file modes ignore it.
- `getrusage`: CPU time is time since boot, maximum RSS the RAM in use.

## Where the inputs come from

- `files/package*.json`: from the Podman VM (an online install with our
  same Node and npm).
- The packages: registry.npmjs.org, pinned by the lockfile.
- Node and npm: downloaded by the kernel (`programs/node/src/dist.rs`).
