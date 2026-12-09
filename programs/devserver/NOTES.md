# devserver

The dev-server scenario as a test: npm installs an app's dependencies and
a Node server runs the app; each re-runs when what it read changed. The
setup is in `src/lib.rs` (the crate's library), shared with
`programs/devserver-host` (the same scenario on a host directory, for
trying it by hand).

- `app/`: the app (`server.js`, a Node `http` server on port 8080 that
  answers with a line built from `is-odd` and `./lib/greet.js`), with
  `package.json` and `package-lock.json` (is-odd only). Here it is copied
  into RAM, so the harness can edit it.
- npm (`npm ci`, Node v26.13.1, npm 11.20.0) fetches the tarballs the
  app's `package-lock.json` pins from a registry mirror the kernel serves
  in a `Net` of npm's own (`Node::npm_tool` without a snapshot,
  `purebin_fetch::mirror`, `--registry http://127.0.0.1:4873/`): each
  from the host cache, or fetched from registry.npmjs.org by the
  downloads' curl, then cached by URL. npm checks their integrity
  against the lockfile; package metadata isn't served (404). npm's
  sockets reach the mirror and nothing else. What it writes in
  `/app/node_modules` is its run's output, ready when npm exits with 0. It re-runs when what it read
  of `/app` changed (`package.json`, `package-lock.json`).
- The server waits for npm (it mounts `deps`, so it needs it): it starts once
  the first tree is published. It has sockets in the scenario's
  `purebin_net::Net` (npm's are in the registry's). It sees the last published
  `node_modules` read-only, and restarts when anything it read changed, in `/app` or in
  `node_modules` (a new snapshot whose files it read differ).
- `node_modules` is mounted over `/app/node_modules` in each program's
  own namespace: it never appears in the app directory.

- `fetch` (`bin/fetch`, a static C program from `user/fetch.c`, musl,
  `zig cc`) is an HTTP client in the same `Net`, a tool: it gets
  `http://127.0.0.1:8080/` and prints the status line and body, its
  stdout its output (`tool.stdout_to("/response")`). Its input is
  `net.serving(8080, server)`: what the server serves, named by the
  server's identity (its key and the inputs its execution started
  with), so the client executes again only when that changes, and is
  answered from the cache when the server serves a state it served
  before.

The app is a `purebin_timeline::Timeline`: its versions are declared up front,
each a tree made from the last by one edit, and the timeline holds one
at a time. Each version is observed (`purebin_timeline::steps`) once the
client has its answer and the server serves the version the timeline
holds (npm done, the server's execution cancelled and started again if
what it read changed, listening): a standing or cached answer doesn't
wait for the server or npm (the server's answer may not change while npm
runs), the observation does. The harness prints the client's response
(from its output), the run counts (`fetch ran Nx`: how often the client
executed), and moves the timeline to the next version (`app.next(step)`).
The last version is observed by a second run of the client, against the
file tree program (`net.serving(7001, files)`), after the others
(`purebin_machine::exit_code::phases`). The edits, version by version:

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

npm is a run of the tool `npm` (`purebin_run`, the action cache its engine):
each execution is stored under what it read; an edit of a file it never
read leaves its result standing (no cache lookup). Under `xtask test`
no earlier record holds for this kernel (its identity is new at each
boot), so the test sees misses first and the hits
the expected output counts; `xtask run` keeps the action cache,
and a second boot of the same kernel finds every execution there.

For the last version (the app unchanged), the same client fetches the
file tree program's view of
`/node_modules/is-odd` (`purebin_dashboard_files`, port 7001 in the same
`Net`), a listing of the published tree. Each server run prints `server:
listening on port 8080`, so restarts show on stdout too. `expected.txt` is this kernel's own output; ~10 s emulated
(npm three times, the server four, `fetch` six), ~2 s with `--accel`.

## node_modules compared with Linux's

At version 4 (semver added, `SEMVER` in `src/main.rs`) the harness exports
npm's output under `/app/node_modules`
(`purebin_posix::fs::export_tree_from`): every file, and a listing of
the tree (types, sizes, link targets: `.bin/semver` is a symbolic link,
semver having a `bin`). `expected_files/app/` holds what npm installs on
Linux from the same lockfile (is-odd 3.0.1, is-number 6.0.0, semver
7.6.3), and the same listing made with `find` (command in
`crates/purebin-posix/src/fs.rs`, `Files::export_tree`). On Linux (a
clean directory with the same `package.json` and `package-lock.json`,
the same cache, Node and npm; Fedora CoreOS 44 in a Podman VM):

```bash
node --single-threaded npm/bin/npm-cli.js install --offline --cache <cache> --no-audit --no-fund --silent
```

gave the same tree twice in a row. npm here runs `npm ci`, which
installs the same tree (63 files).

## What Node takes

- Memory: Node, glibc and its libraries come from the Nix store
  (`purebin_node`), unpacked into RAM with every ELF file on a page of its
  own, so their pages are mapped in place: one run showed 36,566 pages
  shared, 617 copied on write. The store's files are most of the ~600 MiB
  the kernel uses.
- The program break grows up to 64 MiB past the image; glibc's malloc
  then uses mmap.
- Threads: libuv's pool and V8's workers (glibc `clone3`), on all the
  kernel's cores, in 10 ms slices while more are runnable than there are
  cores (the timer preempts).
- libuv's event loop: epoll, an eventfd, `pipe2` pipes (non-blocking).

## Where Node and npm come from

- Node and its whole closure (glibc, libstdc++, ICU, OpenSSL, ...; and
  npm) come from the Nix binary cache: two store
  paths pinned in `crates/purebin-node` (`V26`; `V22` and `V24` work too:
  `Node::v22(downloads)`; shared by all Node kernels;
  `purebin_fetch::nix`), every narinfo's signature and NAR's hash checked, fetched
  the first time and from the cache after that. The store is mounted at
  `/nix/store`; the binary names its loader and libraries there. Not on
  disk, so kernel reports have no symbols for Node's addresses.

## Shortcuts taken

Node's (the server's table is Node's alone, `Node::node_tool`):


- `io_uring_setup` fails with `ENOSYS` (`purebin_posix::unavailable`): libuv falls
  back to epoll and its thread pool.
- `capget`: no capabilities, and real = effective ids, so Node trusts its
  environment variables (`purebin_posix::process::capget_none`).
- There is no `/proc/self/exe`: Node's `process.execPath` falls back to
  `argv[0]`, `node`, which isn't on its `PATH`. Nothing here starts Node
  from Node (`child_process.fork`, npm's install scripts).
- `mprotect`, `madvise`, `prctl` are ignored: all pages stay accessible,
  thread names aren't kept. `munmap` frees the pages' RAM, but the
  addresses are never reused.
- `rseq` fails with `ENOSYS`; signals are never delivered.
- Node looks for `/proc/self/maps`, `/proc/self/cgroup`, `/proc/meminfo`,
  `/proc/version_signature` and `/etc/ssl/openssl.cnf`, and works without
  them (see the summary).

npm's (`Node::npm_tool`), on top of Node's:

- `getppid` is 0 (no parent). `HOME=/root` and `PATH=/usr/bin` are its
  whole environment.
- `fchmodat` does nothing: npm marks `semver/bin/semver.js` executable;
  modes aren't kept (and the comparison is of contents and types).
- `fchownat` does nothing (write-file-atomic, as root, gives its files
  their owner); every file is root's.
- `umask` is kept and returned, but file modes ignore it.
- `getrusage`: CPU time is time since boot, maximum RSS the RAM in use.

The library's for runs (`purebin_run`): changes are noticed only
while the CPU is idle, by re-reading what was read (unless the input
holds the same tree).
