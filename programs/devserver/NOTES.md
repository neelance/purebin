# devserver

The dev-server scenario as a test: npm installs an app's dependencies and
a Node server runs the app; each re-runs when what it read changed. The
setup is in `src/scenario.rs`, shared with `programs/devserver-host`
(the same scenario on a host directory, for trying it by hand).

- `app/`: the app (`server.js`, a Node `http` server on port 8080 that
  answers with a line built from `is-odd` and `./lib/greet.js`), with
  `package.json` and `package-lock.json` (is-odd only). Here it is copied
  into RAM, so the harness can edit it.
- npm (`npm ci`, Node v26.13.1, npm 11.20.0) fetches the tarballs the
  app's `package-lock.json` pins from a registry mirror the kernel serves
  in a `Net` of npm's own (`node.npm_registry()`,
  `purebin_fetch::mirror`, `--registry http://127.0.0.1:4873/`): each
  from the host cache, or fetched from registry.npmjs.org by the
  downloads' curl, then cached by URL. npm checks their integrity
  against the lockfile; package metadata isn't served (404). npm's
  sockets reach the mirror and nothing else. It writes `/app/node_modules` into an
  `Output` published when npm exits with 0. It re-runs when what it read
  of `/app` changed (`package.json`, `package-lock.json`).
- The server waits for npm (it mounts `deps`, so it needs it): it starts once
  the first tree is published. It has sockets in the scenario's
  `purebin_net::Net` (npm's are in the registry's). It sees the last published
  `node_modules` read-only, and restarts when anything it read changed, in `/app` or in
  `node_modules` (a new snapshot whose files it read differ).
- `node_modules` is mounted over `/app/node_modules` in each program's
  own namespace: it never appears in the app directory.

- `fetch` (`bin/fetch`, a static C program from `user/fetch.c`, musl,
  `zig cc`) is an HTTP client in the same `Net`: it gets
  `http://127.0.0.1:8080/` and prints the status line and body.

The app is a `purebin_timeline::Timeline`: its versions are declared up front,
each a tree made from the last by one edit, and the timeline holds one
at a time. `fetch` observes each (`purebin_timeline::steps(fetch, ...)`): it
connects to `net.serving(8080, Some(server))`, so it runs only once the
server serves the version the timeline holds (npm done, the server's
execution cancelled and started again if what it read changed,
listening: `Run::executes_current`). After each run the
harness prints the run counts, moves the timeline to the next version
(`app.next(step)`) and runs `fetch` again (`rerun`). The edits, version by version:

1. `lib/greet.js` (read by the server): the server restarts.
2. `README.md` (read by nobody): nothing restarts.
3. `package-lock.json` reformatted (read by npm): npm re-runs and
   publishes a second tree, with the same files, so the server doesn't
   restart.
4. semver added to `package.json` and `package-lock.json`: npm re-runs;
   the server restarts too, because Node read the app's `package.json`
   (module resolution looks for a package scope).
5. `server.js` uses semver: the server restarts and finds it.
6. The first `package.json`, `package-lock.json` and `server.js` come
   back: npm's reads match its first execution, so the action cache has
   that execution's tree as the run's result and npm isn't executed (a
   cache hit); the server restarts.

npm is a run of the tool `npm` (`sys::run`, the action cache its engine):
each execution is stored with what it read; an edit of a file it never
read leaves its result standing (no cache lookup). `xtask test` gives
every run an empty cache, so the test sees misses first and the hits
the expected output counts; `xtask run` keeps `target/purebin-cache`,
and a second boot of the same kernel finds every execution there.

For the last version (the app unchanged), the same client fetches the
file tree program's view of
`/node_modules/is-odd` (`purebin_dashboard_files`, port 7001 in the same
`Net`), a listing of the published tree. Each server run prints `server:
listening on port 8080`, so restarts show on stdout too. `expected.txt` is this kernel's own output; ~10 s emulated
(npm three times, the server four, `fetch` six), ~2 s with `--accel`.

## Shortcuts taken

All of `programs/npm-install`'s (the same syscall table for both
programs), plus the library's for outputs and re-runs (`sys::rerun`,
`sys::fs::Output`): changes are noticed only while the CPU is idle, by
re-reading what was read (unless the input holds the same tree).
