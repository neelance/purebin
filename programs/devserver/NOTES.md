# devserver

The dev-server scenario as a test: npm installs an app's dependencies and
a Node server runs the app; each re-runs when what it read changed. The
setup is in `src/scenario.rs`, shared with `programs/devserver-host`
(the same scenario on a host directory, for trying it by hand).

- `app/`: the app (`server.js` requires `is-odd` and `./lib/greet.js`,
  prints a line, stays up), with `package.json` and `package-lock.json`
  (is-odd only). Here it is copied into RAM, so the harness can edit it.
- npm (`npm ci --offline`, Node v26.13.1, npm 11.20.0, the cache from
  `programs/npm-install`) writes `/app/node_modules` into an
  `Output` published when npm exits with 0. It re-runs when what it read
  of `/app` changed (`package.json`, `package-lock.json`).
- The server sees the last published `node_modules` read-only, and
  restarts when anything it read changed, in `/app` or in
  `node_modules` (a new snapshot whose files it read differ).
- `node_modules` is mounted over `/app/node_modules` in each program's
  own namespace: it never appears in the app directory.

The harness's editor (a `Subsystem` registered after the rerun rules)
acts whenever the kernel is idle with npm done and the server up, prints
the run counts and makes the next edit:

1. `lib/greet.js` (read by the server): the server restarts.
2. `README.md` (read by nobody): nothing restarts.
3. `package-lock.json` reformatted (read by npm): npm re-runs and
   publishes a second tree, with the same files, so the server doesn't
   restart.
4. semver added to `package.json` and `package-lock.json`: npm re-runs;
   the server restarts too, because Node read the app's `package.json`
   (module resolution looks for a package scope).
5. `server.js` uses semver: the server restarts and finds it.

The server's first run fails (`Cannot find module 'is-odd'`: nothing is
published yet, on the kernel log) and restarts when npm publishes.
`expected.txt` is this kernel's own output; ~10 s emulated (npm three
times, the server five), ~2 s with `--accel`.

## Shortcuts taken

All of `programs/npm-install`'s (the same syscall table for both
programs), plus the library's for outputs and re-runs (`sys::rerun`,
`sys::fs::Output`): changes are noticed only while the CPU is idle, by
re-reading what was read; retired snapshots are never freed.
