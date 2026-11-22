# npm-install

Kernel for `npm install --offline`: npm 11.20.0 on Node v26.13.1 installs
a small project's dependencies from an embedded npm cache, and the
resulting `node_modules` tree is compared with Linux's, file by file.

- The project (`files/package.json`, `files/package-lock.json`):
  `is-odd@3.0.1` (which depends on `is-number@6.0.0`) and `semver@7.6.3`
  (which has a `bin`, so npm makes `node_modules/.bin/semver` a symbolic
  link).
- The cache (`files/cache.tar`, 350 KB): npm's `_cacache` after one online
  install in the Podman VM (packages from registry.npmjs.org), as a GNU tar
  archive (its content paths are up to 159 characters: long-name entries),
  mounted read-only at `/cache` (`sys::fs::ReadOnly::from_tar`).
- npm runs with `--prefix /proj --cache /cache --logs-dir /tmp/npm-logs
  --no-audit --no-fund --silent` (silent: its summary line has a duration).
- `files.export_tree("/proj/node_modules")` sends every file and a listing
  of the tree (types, sizes, link targets); `expected_files/` holds Linux's
  files and the same listing made with `find` (command in
  `purebin/src/sys/fs.rs`, `Files::export_tree`), plus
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

- `files/cache.tar`, `files/package*.json`: from the Podman VM (see above;
  the online install used our same Node and npm, `--cache <dir>`).
- Node and npm: `programs/node/user/fetch.sh` (not committed); without
  them, `xtask test` skips this program.
