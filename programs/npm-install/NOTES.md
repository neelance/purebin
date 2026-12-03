# npm-install

Kernel for `npm install`: npm 11.20.0 on Node v26.13.1 installs a small
project's dependencies from a registry mirror the kernel serves, and the
resulting `node_modules` tree is compared with Linux's, file by file.

- The project (`files/package.json`, `files/package-lock.json`):
  `is-odd@3.0.1` (which depends on `is-number@6.0.0`) and `semver@7.6.3`
  (which has a `bin`, so npm makes `node_modules/.bin/semver` a symbolic
  link).
- The registry: `Node::npm_tool`'s, without a snapshot (`purebin_fetch::mirror`), a
  mirror of registry.npmjs.org's tarballs that the kernel serves over
  plain HTTP in a `Net` of npm's own; npm's sockets reach it and nothing
  else. Each tarball comes from the host cache, or is fetched by a
  restricted fetcher (curl from the Nix store) and cached by URL; npm
  checks it against the lockfile's `integrity` (SHA-512). Package
  metadata isn't served (404): `npm install` with a complete lockfile
  doesn't ask for it (checked: 3 requests, all tarballs).
- npm runs with `--registry http://127.0.0.1:4873/ --prefix /proj --cache
  /tmp/npm-cache --logs-dir /tmp/npm-logs --no-audit --no-fund
  --no-update-notifier --silent` (silent: its summary line has a
  duration; without `--no-update-notifier` npm asks for its own
  metadata).
- `purebin_posix::fs::export_tree_from(out, "/proj/node_modules")` (`out`: the
  run's output) sends every file and a listing
  of the tree (types, sizes, link targets); `expected_files/` holds Linux's
  files and the same listing made with `find` (command in
  `crates/purebin-posix/src/fs.rs`, `Files::export_tree`), plus
  `package-lock.json`, which must stay unchanged.

On Linux (a clean directory with the same `package.json` and
`package-lock.json`, the same cache, Node and npm):

```bash
node --single-threaded npm/bin/npm-cli.js install --offline --cache <cache> --no-audit --no-fund --silent
```

gave the same tree twice in a row. purebin matches it: 63 files, ~30,000
syscalls, under 1 s with `--accel`, 528 MiB of RAM (the Nix store
included).

## Shortcuts taken

All of `programs/node`'s npm process's, plus:

- `fchmodat` does nothing: npm marks `semver/bin/semver.js` executable;
  modes aren't kept (and the comparison is of contents and types).
- `umask` is kept and returned, but file modes ignore it.
- `getrusage`: CPU time is time since boot, maximum RSS the RAM in use.

## Where the inputs come from

- `files/package*.json`: from the Podman VM (an online install with our
  same Node and npm).
- The packages: registry.npmjs.org, pinned by the lockfile.
- Node and npm: downloaded by the kernel (`purebin_node`).
