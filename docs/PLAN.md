# purebin plan

## Goal

Run a single, specific Linux binary on a tiny custom kernel. Not a general
Linux clone: **purebin** is a Rust library with the pieces such a kernel needs,
and each program gets its own small kernel crate that implements only the
system calls that program makes, with whatever shortcuts are safe for it.

The real target user is an AI agent. Writing a kernel for a new program should
be a tight loop:

1. Scaffold the program crate with one command.
2. Run it.
3. The kernel stops at the first unimplemented system call and prints a precise report.
4. Implement or fake that call (reuse a library handler, or write a few lines).
5. Repeat until the output matches the expected output.

## Decisions

| Topic | Decision |
|---|---|
| Architecture | AArch64 on QEMU `virt` (native speed on Apple Silicon) |
| Binaries | Static or dynamically linked (the dynamic loader and libraries are files). Built ourselves: `zig cc -target aarch64-linux-musl` for C, Rust's `aarch64-unknown-linux-musl` for Rust. Prebuilt static binaries later. |
| Per-program kernels | Library of ready-made handlers; each program crate picks them and overrides with custom code where useful |
| Dynamic linking | The kernel loads `PT_INTERP`; the loader maps libraries from in-memory files (copies) |
| Kernel target | `aarch64-unknown-none-softfloat`: the kernel never touches FP/SIMD, so traps needn't save those registers |
| Address space | One TTBR0 table for kernel identity map and program; 39-bit VA, 4 KiB pages, user pages RWX |
| Configuration | None: no config files, no command-line options for kernels (see below) |
| Terminology | The *harness* is a kernel's definition: the kernel crate's `src/main.rs` (`setup`) |

### Code, not configuration

A kernel is configured by its Rust code, its harness, and only by its code. There is no
configuration language: no config file, no manifest, and no xtask options
that change what a kernel does (input files, arguments, environment,
memory, handlers). Everything a program needs, its binary, argv, files,
stdin, handlers, exports, is written in `setup` with the library's API.

Why: code already gives all the flexibility one might need, which is the
reason purebin is a library. A configuration format would be a second, weaker
language next to Rust: it covers the cases someone anticipated, then grows
options until it is a bad programming language. Code can compute paths,
generate files, wrap a ready-made handler, or do something nobody planned
for, and the compiler checks it.

Consequences:
- To run a program on different input, change (or copy) its kernel crate.
  Running on other input means a different kernel; that's the point of
  per-program kernels.
- When something is awkward to express, improve the library API (a helper
  function, a builder method), not xtask.
- xtask options choose *how* to run a kernel (`--accel`, `--release`,
  `trace --only=...`), never *what* the kernel does.

One exception, named and narrow: **kernel arguments**. A harness may
declare an argument in code (`purebin::kernel_arg!("rev")`) and decide
what its value means; `cargo xtask run <program> rev=main` gives a value
(xtask refuses names the kernel doesn't declare). They exist for inputs
that must not change the kernel image: a git revision to check out, where
a new image per commit would miss every cached action (actions are keyed
by the image). `xtask test` gives none: the harness's default is tested.

## Layout

```
purebin/                  workspace
  crates/purebin/         the core (no_std): boot, uart, console,
                          exceptions, mmu, elf loader, user stack + auxv,
                          syscall dispatch, threads, reports
  crates/purebin-*/       subsystems, one crate per layer: posix (files,
                          descriptors, processes, ...), net, host, dashboard,
                          dashboard-files, fetch (downloads, Nix), node, git, map; a kernel
                          depends on the ones it uses
  programs/<name>/        one kernel crate per program: main.rs, the binary,
                          expected.txt, NOTES.md (shortcuts taken)
  xtask/                  host tool: new / run / trace / test
  docs/WRITING_A_KERNEL.md   the guide an AI reads first
  CLAUDE.md
```

Target shape of a program kernel:

```rust
#[purebin::main]
fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/hello"), &["hello"]);
    let root = sys::fs::Ram::new();
    root.file("/data.txt", include_bytes!("../data.txt"));
    p.syscall(nr::WRITE, sys::console::write);      // ready-made
    p.syscall(nr::MUNMAP, sys::ignore);             // shortcut, visible here
    // Shortcut: this program only asks for the terminal size.
    p.syscall(nr::IOCTL, |_ctx, _args| Ok(0));      // custom
}
```

## Shortcuts taken everywhere

- One process per program, each program in its own address space (a
  kernel may run several programs). No `fork`. Threads (`clone`) are
  scheduled cooperatively on the one CPU: switches only at blocking
  syscalls, no timer interrupts.
- ELF segments are mapped up front; the stack, `brk` and anonymous `mmap`
  are demand-zero (reserved address space, a page per first touch).
- Files are byte arrays compiled into the kernel, read-only by default.
- Signals accepted and ignored. Time from the hardware counter.
- Strict by default: unknown syscall halts with a report. Permissive mode
  returns `-ENOSYS` and logs instead.

## AI-friendliness features

- **Readable stop reports:** syscall name, decoded arguments, PC. Crashes
  decoded into words (e.g. "data abort, write, translation fault at 0x…"),
  with the PC symbolized on the host.
- **Separate channels:** program output → UART (QEMU stdout); kernel logs →
  a second UART (QEMU stderr); program exit code → xtask's exit code (via an
  exit marker on that UART; semihosting was replaced so `--accel` works). Tests are a plain
  comparison.
- **Trace mode:** logs every syscall like `strace` (macOS can't run Linux
  binaries, so this is the only way to watch them).
- **`xtask new <name> <binary>`** scaffolds a program crate.
- **NOTES.md per program** records the shortcuts taken.

## Milestones

- **M0 — restructure.** Workspace with library + a smoke-test program,
  semihosting logging and exit codes, `xtask run` / `xtask test`.
- **M1 — hand-written assembly binary** (`write` + `exit`). ELF loader,
  page tables, drop to EL0, SVC trap and syscall dispatch. Strict-mode stop
  reports, trace mode, `xtask new`.
- **M2 — static C hello world (musl).** Initial stack with argv/envp/auxv,
  `set_tid_address`, `writev`, `ioctl`, `brk`/`mmap`.
- **M3 — Rust `std` hello world.** `mmap`, `sigaltstack`, `rt_sigaction`,
  `getrandom`, etc.
- **M4 — a program that reads a file** (e.g. `wc`, or Lua running a script).
- **M5 — test the workflow.** Give a fresh agent only the guide and a new
  binary; fix whatever it trips over.

## Beyond the plan

- Typed handler arguments (`handler!`, `UserPtr<T>`, `FdNum`) and a syscall
  summary at exit, both borrowed from Fuchsia's Starnix.
- Writable in-memory files: create, write, truncate, rename, unlink;
  embedded files are copied on first write. Tested by `programs/files`
  (expected output from macOS running the same C program) and
  `programs/sqlite3-rw` (SQLite creating a database with a rollback journal;
  expected output from the Mac's sqlite3).
- `files.export(path)` (was `k.export`): at exit the kernel announces where each file is in
  memory and xtask copies it out over QMP (`pmemsave`); `xtask test`
  compares them with `programs/<name>/expected_files/`. (A first version
  sent the bytes over the UART: 8 MiB took 7 s emulated, 22 s with HVF;
  now 100 MiB takes ~0.5 s.)
- Hardware acceleration (`--accel`, macOS HVF). Semihosting was replaced by
  a second UART so the same kernel runs in both modes. Trade-offs:
  xtask's module docs; measurements: `programs/bench*/NOTES.md`.

## Status

- [x] Bare-metal boot on QEMU virt (EL1, PL011 UART)
- [x] M0
- [x] M1
- [x] M2 (zig's musl uses Zig's malloc: mmap only, no brk; brk tested directly)
- [x] M3
- [x] M4 (Lua 5.4.7 running a script over an embedded data file)
- [x] M5 — three fresh agents built kernels from the guide alone: sysinfo
  (C, 7 runs), hashfiles (Rust std + files, 4 runs), sqlite3 (SQLite shell on
  a read-only database, 10 runs, on Sonnet). Each friction log is in
  `programs/<name>/FRICTION.md`; all findings are fixed. Biggest lesson: a
  handler that returns an error for a case it doesn't support fails silently
  (SQLite said "disk I/O error"), so such refusals now log `UNSUPPORTED`.
- [x] M6 — a Go program (`programs/gostuff`: goroutines, channels, mutex,
  WaitGroup, a timer). Added by a fresh agent: threads on the single CPU
  (`clone`, `futex`, `nanosleep`, `sched_yield`, per-thread FP/SIMD and
  TLS), `eventfd`/`epoll` for Go's timers, demand-zero `mmap`, deadlock
  reports. `programs/threads` (musl pthreads) tests FP/TLS across switches.
  Friction log: `programs/gostuff/FRICTION.md`; fixed afterwards: a
  "how the kernel works" section in the guide, `trace --only=...`, plain
  `cargo build` in a program crate, notes on Go's address hints and on
  stray directories under `programs/`.
- Compared with Starnix and gVisor (memory, threads, files). Fixed the
  Linux behaviors we got wrong: futex `REQUEUE` (musl's condvar broadcast
  deadlocked) and `WAIT_BITSET`, `EPERM` for epoll on regular files (Go),
  epoll timeouts kept across wake-ups, `MAP_FIXED_NOREPLACE`, `brk`
  shrink, `mmap` kept below the stack, short counts from `writev`/`readv`,
  negative `pread`/`pwrite` offsets, `EBADF` before `EFAULT`, `F_SETFL
  O_APPEND`, `pwrite` on `O_APPEND`, trailing-slash and long-path errors,
  `st_nlink` after unlink. `programs/edgecases` checks each one; its
  expected output comes from a real Linux kernel (arm64, in a VM). The
  design ideas from that comparison we didn't adopt are in `docs/IDEAS.md`.
- The stack (now 8 MiB) and the program break are demand-zero like `mmap`.
  Each ready-made handler's shortcut is a one-line note in `purebin::ready::ALL`,
  shown in stop reports and the syscall summary; the guide's handler table
  is gone in favor of that list.
- [x] M7 — esbuild (Go, a real-world tool) bundling a small TypeScript
  project into `/out/bundle.js` and `/out/meta.json`, byte for byte as on
  macOS (`programs/esbuild`). Added by a fresh agent: directories in the
  in-memory file system (`mkdirat`, `getdents64`, `rmdir`, opening a
  directory, `S_IFDIR` stat; parents created on demand), with Linux-checked
  cases in `programs/edgecases`. Friction log: `programs/esbuild/FRICTION.md`;
  fixed afterwards: the summary counts failed calls per syscall with their
  errnos and lists missing system files the program looked up (a kernel
  limitation esbuild reported as "Could not resolve" showed 0 UNSUPPORTED);
  `xtask test` ends a failure with a one-line summary of what failed; guide
  notes on Go builds and large binaries.
- Dynamic linking (towards `npm install` with the official Node.js build,
  which links against glibc): the kernel loads the program's dynamic
  loader from the in-memory files and starts there; `mmap` of a file
  copies its bytes in. `programs/hello-glibc` (glibc's loader, libc, libm
  and libdl from Fedora; expected output from Linux). Reports name the
  library for an address (`(libc.so.6+0x9f770)`) and xtask symbolizes it;
  `xtask new` lists the loader and needed libraries.
- Next: subsystems and a syscall table per program (since done; the reasons are in `purebin_posix`'s docs). File descriptors
  and file systems become subsystem instances that handlers are bound to,
  dropped by the linker when unused; later, several programs per kernel,
  each with its own syscall table.
  Step 1 done: `purebin::ready::ALL` no longer links every handler into every kernel,
  and `expected_absent` lets `xtask test` check that a kernel doesn't link
  what it doesn't use (`programs/hello-asm`).
  Step 2 done: a kernel heap (`heap.rs`, tested by `programs/heap`).
  Step 3 done: file descriptors are a subsystem (`sys::fd::Fds`, with
  `dup`), files by path and eventfd/epoll are bound to it (`sys::fs::Files`,
  `sys::poll::Poll`), and programs that only print use `sys::console`.
  Step 4 done: mounts (`files.mount`), the file table is `sys::fs::Ram`,
  `Kernel` has none any more (`root.file`/`files.export` replace
  `k.file`/`k.export`); `programs/mounts` checks mount behavior against
  Linux.
  Step 5 done: `sys::fs::ReadOnly` serves embedded files in place and
  refuses changes with `EROFS` (checked against a read-only tmpfs).
  Step 6 done: `k.program(...)` returns the program's handle; handlers
  are registered with `p.syscall(...)` (each program has its own syscall
  table). Still one program per kernel.
  Step 7 done: several programs per kernel, each in its own address
  space with its own syscall table, connected by pipes (`programs/pipeline`:
  `lua | wc`, as on Linux).
- `programs/cpp-threads`: a dynamically linked C++ program with glibc's
  threads (`clone3`, new `sys::thread::clone3`), exceptions across
  threads and `thread_local`, matching Linux. A step towards Node.
- RAM raised to 1 GiB (all of the kernel's identity-mapped block), and
  big binaries are no longer in memory twice: pages of a page-aligned
  embedded binary or library (`include_aligned!`) are mapped in place,
  shared and copy-on-write, by the ELF loader and by `fds.mmap()`.
  esbuild: 2,537 pages (10 MB) shared, 16 copied on write.
- [x] M8 — Node.js: the official v26.13.1 build (150 MB, glibc) runs
  `node --jitless -e ...` (`programs/node`), matching Linux, in about a
  second emulated. It took: 1 GiB of RAM and shared copy-on-write pages
  (29,429 shared, 70 copied), a program break that stops below the device
  region, `pipe2` and non-blocking pipes for libuv, and new ready-made
  handlers (`gettimeofday`, `clock_getres`, `capget_none`, `sysinfo`,
  `sys::unavailable` for `io_uring_setup`, `prctl` as `sys::ignore`). The
  binary isn't committed: the kernel downloads it (`purebin_fetch::download`,
  `programs/node/src/dist.rs`; before that, a `fetch.sh` script did).
  Next towards `npm install`: npm's files (`fs::Tar`), symlinks. V8's JIT
  works too, with `--single-threaded`: its background compiler threads
  starve without preemption (measured; `programs/node/NOTES.md`).
- Symbolic links: `Files` resolves paths one component at a time,
  following links (across mounts, `ELOOP` after 40) as Linux does; links
  in `Ram` and `ReadOnly`; `symlinkat`, `readlinkat`, `lstat`,
  `O_NOFOLLOW`. Creating under a missing parent is now `ENOENT`, as on
  Linux (`root.dir` gives programs the directories they expect).
  `programs/links` and `programs/mounts` match Linux.
- npm: `npm --version` (npm 11.20.0 on Node v26.13.1) matches Linux
  (`programs/npm`, 3,438 syscalls, ~2 s emulated). npm's files come from
  one tar archive (`sys::fs::ReadOnly::from_tar`); new ready-made
  handlers `files.statx()`, `fds.preadv()`/`pwritev()`,
  `process::getppid`, `sys::no_sockets`.
- [x] M9 — `npm install --offline`: npm installs `is-odd` (with its
  dependency `is-number`) and `semver` (with a `.bin` link) from an
  embedded npm cache into `/proj/node_modules`; all 63 files and the tree
  listing match Linux's (`programs/npm-install`, ~28,000 syscalls). New:
  `files.export_tree`, `FileSystem::children`, ready-made `umask` and
  `getrusage`. The goal set at the start of M8 is reached, offline and
  without install scripts.
- Toward the dev-server scenario (programs restarted when what they read
  changes): memory can be freed (free lists of frames and runs; address
  spaces torn down; `Ram` buffers freed), and `Program::restart()`
  restarts a program in the kernel. `programs/restart` runs Lua 20 times
  with flat memory.
  A host directory can be mounted: `purebin_host::Host::new(host_dir!("..."))`
  reads it live over 9P (virtio-9p on virtio-mmio, `purebin::virtio`);
  the harness declares the directory and xtask shares it with QEMU
  read-only. `programs/hostfs` matches Linux on a read-only bind mount.
  Reads are tracked: `files.track(fs)` records what a program saw of a
  file system (existence and kind of every path resolved, misses
  included; content hashes, SHA-256, of files and listings opened; stats;
  link targets), and `Reads::changed()` names the first path that would
  now look different (`programs/reads`).
  The dev-server scenario works (`programs/devserver`, and
  `programs/devserver-host` on a real host directory): `npm ci --offline`
  writes `node_modules` into an `Output` (`Publish::Exit`), a Node server
  reads the last published tree, and `sys::rerun::when_changed` restarts
  each program when what it read changed: an edit to a file the server
  read restarts it, one to a file nobody read restarts nothing, a
  reformatted lock file reruns npm without restarting the server (its
  files in the new snapshot are the same). New: `Subsystem::idle` and
  `keeps_alive`, `Program::named`, `Program::exit_status`, and
  `Program::start_after` (the server waits for npm's first publish).
- Networking, step 1: `purebin_net`, TCP sockets between programs in the
  kernel (a `Net` namespace of ports, `Sockets` per program: `socket`,
  `bind`, `listen`, `accept4`, `connect`, addresses, options, `shutdown`,
  `sendto`/`recvfrom`), no TCP/IP: a connection is two in-kernel byte
  streams. `programs/sockets` matches Linux over loopback. Step 2: the
  dev-server scenario's server is a Node `http` server, and a C client in
  the same `Net` fetches from it after every change (blocking `connect`
  and `read` across programs, Node's epoll and `accept4`). Step 3:
  `net.reachable_from_host(purebin_net::host_port!(8080))` lets
  `127.0.0.1:8080` on the Mac reach port 8080 in the kernel (QEMU's
  user-mode network with `restrict=on`, `virtio-drivers`' virtio-net,
  smoltcp at 10.0.2.15, bridged into the `Net`'s listeners); devices are
  polled while the CPU idles (`Subsystem::poll`). 9P now runs on
  `virtio-drivers`' transport too. `devserver-host` answers `curl` from
  the Mac (live edits, parallel requests, 1 MB uploads in ~25 ms).
- A web dashboard served by the kernel (`purebin_dashboard`): each re-run
  rule's program, status, restarts and what triggered the last one, with
  everything it read (hashes, misses); outputs and when they were
  published; a live, read-only view of chosen file systems. One HTML file
  with plain JavaScript polling `/api/state` and `/api/files` once a
  second. `devserver-host` serves it on http://127.0.0.1:7000/; the
  `devserver` test fetches a listing from it.
- An action cache on the host (`purebin_host::cache`): blobs and tree manifests
  by SHA-256, and per action (kernel identity + name) records of a run's
  read set and output tree. `cache.action(...)` replaces a rerun rule: a
  hit publishes the recorded tree without running the program, a miss
  runs it and stores the result. The kernel writes it over 9P (the
  client, now `p9.rs`, gained `Tlcreate`/`Twrite`/`Tmkdir`/`Trenameat`).
  In the dev-server scenario a second boot of the same kernel doesn't run
  `npm ci` at all; the test (with an empty cache) hits within one boot.
  Any program may now wait at boot (`start_after`), the first too.
- Downloads (`purebin_fetch::download`): a pinned `.tar.gz` fetched by a restricted
  program (`tools/fetch`: rustls with ring, Mozilla's roots), allowed to
  reach only its declared host (`sockets.allow_outbound`; the kernel
  resolves the name and gives it `/etc/hosts`), with the host's clock and
  real randomness (virtio-rng) as explicit grants. The kernel verifies
  the SHA-256, unpacks (gzip + tar, streamed; binaries page-aligned) and
  caches by the archive's hash. Programs can get their binary later
  (`program_later`, `set_binary`). `devserver-host` downloads Node and npm
  from nodejs.org: first boot 75 s to a running server, then 5 s from the
  cache. Kernel stacks got guard pages (the download's unpacking overflowed
  the old 64 KiB trap stack and silently wiped the program list); the trap
  stack is 256 KiB.
- All Node tests use the download (no `fetch.sh`): one shared setup
  (`programs/node/src/dist.rs`). The archive is a blob too, so other paths
  from it unpack without fetching; blobs and trees are checked against
  their names when read. `xtask test` fills each test's fresh cache with
  the content-addressed part of `target/purebin-cache` (hard links) and
  takes new content back: from an empty cache the four Node tests take
  78 s (one download), then the whole suite takes 11 s with `--accel`.
  The boot stack is 256 KiB as well (a cached archive unpacks before the
  first program); the host network keeps the kernel up only for forwarded
  ports and open connections.
- What those bugs taught, built in: one kernel stack (boot, setup, idle
  hooks and traps all run on the 256 KiB trap stack; which stack ran a
  piece of work had depended on timing). One decision point for
  liveness: the scheduler goes on, exits or reports a deadlock, and a
  thread says when only the host can wake it (`ctx.block_for_host`)
  instead of subsystems guessing with `keeps_alive`, which now only means
  "work may come from outside". Kernel faults report the kernel's sp and
  xtask names kernel functions. `programs/stuck` tests the failure exit
  (deadlock with exports): an empty exported file made the kernel clean
  the cache at address 0, a fault only under `--accel`.
- JSON through `serde_json` (no std, `alloc`): `purebin_npm` reads the
  lockfile into typed structs and writes cache index entries with
  `Serialize`, instead of its own parser (~180 lines). Its `memchr`
  compiles NEON code for aarch64 but calls it only with the `neon`
  target feature, which the soft-float target doesn't have; the FP/SIMD
  scan confirms none of it is linked (cargo warns about it as a future
  incompatibility). ~175 KB more code in kernels using `purebin_npm`.
- Many npm packages at once (tried with a 150-package lockfile): curl
  downloads up to 15 at once (`--parallel --parallel-max-host 15`, npm's
  maxsockets), 105 packages in 15 s instead of 35 s. That test found
  three problems, fixed: `munmap` was ignored, so curl's allocator ran out
  of RAM (it frees the pages now, in every harness; addresses stay
  reserved); devices were polled only while no thread could run, so curl
  polling an always-writable socket starved its own packets (they're
  polled at most every millisecond after a syscall too); and `purebin_npm`
  fetched packages for every platform (esbuild's 25 builds), which npm
  skips: it follows the lockfile's `os`/`cpu`/`libc` now (Linux, arm64,
  glibc).
- The fetcher is curl now (stunnel/static-curl, static musl, OpenSSL with
  an embedded CA bundle), downloaded by `tools/curl/fetch.sh` pinned by
  SHA-256 and not kept in git; our own Rust fetcher (`tools/fetch`) is
  gone. The kernel writes curl's config (`/in/list`): what to download and
  `resolve` lines with the addresses it resolved itself, so curl needs no
  DNS. curl reuses one connection per host. (Later curl from the Nix
  store instead, its closure put into the cache by xtask before boot:
  no binary embedded.) It needed a real `ppoll`
  (`poll.ppoll()`), `OPENSSL_armcap` (OpenSSL probes the CPU with
  `SIGILL`), and socket options. Found on the way: `Ram::file` on an
  existing path added a second entry that lookups never saw (a fetcher's
  second `/in/list`); it replaces the file now.
- npm without an embedded cache: `purebin_npm` makes npm's cache from the
  lockfile. Each package it pins (URL, SHA-512 integrity) comes from the
  host cache or from registry.npmjs.org through the restricted fetcher
  (`fetch --list`, only that host), is checked, and is laid out as npm's
  `_cacache` (an experiment showed `--offline` needs only the tarballs
  and minimal index entries, no registry metadata). npm itself gets no
  network. The lockfile is read from the project's file system before
  every npm start: `StartSignal::ready` lets a signal hold a program at
  every start, not just the first (the cache rule uses it too: it alone
  decides whether npm runs), so when the dev server's lockfile gains a
  package, npm waits while it is fetched. `files/cache.tar` is gone.
- Downloads as one reusable subsystem: `purebin_fetch::download::Downloads::new(k,
  cache, net, host_entropy!())` owns the fetcher (curl, its syscall table, from the
  library) and the hosts it may reach (`downloads.allow(outbound!(..))`).
  Its unit is a pinned file, `downloads.file(url, Hash::Sha256 | Sha512)`:
  looked up in the cache by hash, else fetched, checked, stored. The
  archive (`downloads.archive(url, sha256)`) and npm's cache
  (`NpmCache::new(downloads, ..)`) are layers on it, and every missing
  file goes into one parallel curl run (Node and the packages together).
  A file that can't be had is logged and given to its layer as missing
  instead of stopping the kernel; the harness-side `fetcher()` is gone.
- Mapped build steps (`purebin_map`): a harness function maps an input tree
  to runs of a tool (arguments only); each run sees the input read-only
  and writes its own `/out`, and is cached on its own with the reads it
  made (the action cache's records, now shared code), so an input change
  reruns only the runs that read what changed. Outputs are merged into
  the input (conflicts publish nothing) and published as a snapshot.
  Each run is a process of its own (`Template::spawn`, released when
  done), at most `workers` at once, interleaved on the one CPU.
  `programs/codegen` edits its input step by step: hits, a conflict, a
  failing run, a removed run.
- Git checkouts (`purebin_git`): gitoxide's static `gix` (a pinned release,
  `tools/gix/fetch.sh`, with Mozilla's CA bundle) runs restricted: `gix
  remote refs` resolves a branch or tag on every boot, `gix clone --depth
  1 --revision <commit>` fetches; the tree is cached by commit id
  (`downloads/`), so a commit already seen needs no network. Real git
  would need `fork`/`exec`; gix is one process. (Later replaced by git
  from the Nix store, once `sys::spawn` and `purebin_fetch::nix` existed: see
  `purebin_git`'s docs.) It needed edge-triggered
  epoll (tokio's wake-up eventfd is never drained: level-triggered
  reporting made it spin), now counted per readiness change
  (`fd::readiness_changed`), plus `clock_nanosleep` and `Fds::stdout`
  (a program's stdout into a file, kept across restarts). Kernel
  arguments (`kernel_arg!`, the exception to "code, not configuration")
  give the revision without a new kernel image.
- Alpine's git (dynamically linked, musl) runs local commands
  (`programs/git-local`): four packages pinned and downloaded like Node
  (an `.apk` is concatenated gzip members: the archive code reads them
  as one stream), musl's loader finding libraries in mounted trees
  through `/etc/ld-musl-aarch64.path`. Commit ids match git on the host.
  It brought a working directory (`files.chdir()`/`getcwd()`),
  `sys::fs::Dev` (`/dev/null`, `/dev/zero`), `faccessat(X_OK)` on
  directories, `files.linkat()` (`EPERM`: git renames instead), and
  archives as start signals (a program waits for its libraries).
  (Removed later: `programs/git-clone` runs those commands and more with
  git from the Nix store.)
- No limit on programs or subsystems: `setup` decides how many (loops,
  helpers), so the kernel's lists grow while it runs and are frozen after
  (`kernel::Table`, in memory from the page allocator: still no heap in
  the core). Adding one later panics; nothing does.
- Second comparison with Starnix and gVisor, for simplicity (details and
  what's left in `IDEAS.md`). Built: a descriptor layer (`sys::fd::Open`)
  that owns the access mode, offset, `O_APPEND`, `O_NONBLOCK` and
  blocking for every kind of file, so files only say `EAGAIN` (11
  `status_flags` implementations, four copies of seek, the non-blocking
  flags in pipes and sockets, and `Ctx::blocked`/`cancel_block` went;
  eventfds can block now); one byte channel for pipes and sockets
  (`sys::pipe::Chan`), with Linux's `EPOLLHUP`/`EPOLLERR` for pipes; one
  `getdents` helper. Fixed what it found: `brk` shrink bypassed
  copy-on-write, a restart after an exit ended the program twice,
  `connect` lost a bound port, realtime futex timeouts ignored the host
  clock, short timers starved idle subsystems, a page replaced by a
  mapping leaked, a malformed tar could panic, `writev` went on after a
  short write, and several errnos (`dup3`, `epoll_ctl` on itself, renaming
  a mount root). `programs/edgecases` checks them against Linux.
- FP/SIMD in the kernel, on purpose: `simd::with` saves the program's
  registers around kernel code that uses them; SHA-256 uses the CPU's
  instructions through it (assembly; ~140x the software speed, 3.4 GB/s
  with `--accel`), checked against `sha2` in debug builds.
  `--fp-save-always` builds kernels that save them on every trap instead,
  as a diagnostic. (A feasibility check showed rustls with the pure-Rust
  RustCrypto provider runs in the kernel; the plan is to run TLS/HTTP as
  a restricted program instead, see the download design.)
- Harness API: `syscalls!(p, { READ => fds.read(), ... })` registers
  several syscalls (sugar over `p.syscall`); registering one twice panics
  at boot (it found three duplicates in `programs/mounts`);
  `ctx.program()` for handlers; `sockets.register(p)` adds every socket
  syscall. A table type with `replace`/`extend` was tried and dropped:
  helpers stay plain functions taking `p`.
- Soundness: a program's state is borrowed through a checked guard
  (`StateRef`, like `RefCell`'s): the dispatcher used to hold `&mut` to
  it across every handler, `restart` and the loader across calls that
  took it again (undefined behavior, even on one core). Borrows are short
  now; an overlap panics, and reports use `try_state()`.
- First dependencies: `sha2` in the kernel (its software backend forced:
  its default backend uses NEON), `object`, `rustc-demangle` and
  `cpp_demangle` in xtask. `xtask test` checks every kernel for FP/SIMD
  instructions.
- The library split into crates (`crates/`), one per layer: core
  (`purebin`), `purebin-posix`, `purebin-net`, `purebin-host`,
  `purebin-dashboard`, `purebin-fetch`, `purebin-npm`, `purebin-git`,
  `purebin-map`. A kernel's `Cargo.toml` names what it can do at all.
  First the cycles went: the clock, pids and memory layout moved into
  the core, the dashboard's `Rule` into `rerun`, `download` and `nix`
  share a crate (each needs the other). The ready-made handler list
  moved to the core as strings (`ready_list.rs`); `purebin-all` includes
  it to check every path. What one crate needs from another but
  harnesses shouldn't use is `#[doc(hidden)] pub`; `Program` got
  `index()`, `cwd()` and `set_cwd()` instead of exposing its state.
- `purebin-node`: what the five Node kernels shared by including
  `programs/node/src/dist.rs` (`#[path]`) is a crate, with `purebin-npm`
  as its `npm` module (npm's cache only matters to npm, which runs only on
  Node). One version (`V26`); a `Version` is two store paths, added when a
  program needs another. `node.mount(root, files)`: the store and
  `/proc/self/exe`. On the way: the `node` kernel declared
  registry.npmjs.org though it never fetches packages. `#[used]` kept a
  record even when the code declaring it was dropped, and records of one
  kind shared one input section per object file; now each record has a
  section of its own (`concat!` with `module_path!`/`line!`/`column!`),
  no `#[used]`, and the linker script gathers them.
- Node 22 and 24 next to 26 (`purebin_node::V22`, `V24`), from the same
  Hydra evaluation (they share glibc and most libraries). Checked by
  switching the kernels by hand: `node` prints v22.23.5 and v24.22.2,
  `npm --version` 10.9.9 and 11.19.1 (these read with `pread64`, now in
  the `npm` kernel's table), `npm-install` passes on both. The tests run
  26 only.
- Groups of syscalls: most generic groups ("glibc startup", "memory")
  appear only in part (harnesses register what their program calls), so
  no helpers for them. Two that fit: `poll.register_epoll(p)` (the three
  epoll calls, useless one without the others) and `node.register(p,
  fds, files, poll, pipes)`: the 46 handlers all four Node tables shared
  (the loader, memory, threads, clocks, identity, libuv's loop, stdio;
  nothing reaching outside the kernel). npm's 8 and an install's 7 more
  stay in the harnesses, as do sockets.
- Kernels side by side: xtask fails with a clear message when a port a
  kernel forwards (`host_port!`) is taken on the Mac (QEMU's error was
  easy to miss), and `host_port_any!(port, name)` forwards from any free
  port, printed with its name. The dashboard uses it
  (`dash.reachable_from_host()`, port 7000 in the kernel), so two kernels
  with a dashboard run at once. (`host_port` records grew to 32 bytes:
  the port, "any", a name.)
- A kernel's own address (vmnet): vmnet-helper (Homebrew tap, macOS 26+)
  creates host-only vmnet networks without root (QEMU's own vmnet
  backends still need root on macOS 27). xtask starts it on a free
  `10.77.<n>.0/24` (a lock file in `target/purebin-vmnet` while it
  starts), connects QEMU with `-netdev dgram`, and names the card's MAC
  and the kernel's address in fw_cfg (`opt/purebin/net`). `purebin-net`
  runs a second smoltcp interface there for incoming connections only
  (no route; outbound and DNS stay on the restricted user-mode card) and
  announces itself with a gratuitous ARP (vmnet-helper learns its client
  from the first packet). Two `devserver-host` run side by side on 8080
  and 7000. Without the helper, ports are forwarded as
  before.
- The file tree as a program: `purebin_dashboard::files` runs `bin/files`
  (Rust std, static, 460 KB; source in `crates/purebin-dashboard/user`)
  on port 7001, serving its own page (`files.html`, refreshing once a
  second) and the same `/api/files` JSON the kernel dashboard served
  (the devserver test's comparison didn't change). Its table: sockets,
  reading the trees mounted under its `/srv`, and Rust's runtime. The
  kernel dashboard lost its file view and links to it
  (`dash.link("Files", files::PORT)`, the page's host at that port). Found
  on the way: a woken thread runs only once the running one blocks, so
  while npm installs (many syscalls, none blocking) the file tree waits;
  most visible under `trace`.
- A time slice: a thread that has run for 10 ms (`thread::SLICE_NS`)
  gives way at its next syscall when another is runnable (still no timer
  interrupts). While npm installed under `trace`, the file tree program
  timed out; now it answers in ~15 ms. The test suite's times didn't
  change, and the thread tests stayed stable over repeated runs.
- The dashboard as a program too: `purebin_dashboard::serve(k, net)` runs
  `bin/dashboard` (Rust std, static, 435 KB; built with `bin/files` from
  one crate, `user/`, sharing a small HTTP library). Its only file is
  `/state/state.json`, made by the kernel at each open: `sys::fs::Generated`
  (files whose bytes a closure returns, a snapshot per descriptor, like
  `/proc`). Its table: sockets, `openat`/`read`, Rust's runtime. The
  kernel no longer serves HTTP itself (`Net::listen_in_kernel` and its
  `KernelListener`/`KernelConn` are gone), and the dashboard answers
  while programs run, not only when the CPU idles.
- The file tree in a crate of its own, `purebin-dashboard-files`
  (`serve`, `FileTree`, `PORT`): the dashboard only links to it by port.
  The HTTP library of both programs is in `purebin-dashboard/user`.
- Ports reachable from the host only at the kernel's own address:
  vmnet-helper is required for them (xtask fails with the install
  command), and forwarding on QEMU's user-mode network (`hostfwd`,
  `host_port_any!`) is gone; that network is only for outbound
  destinations. `net.forward_from_host` is now `reachable_from_host`
  (also on the dashboard and the file tree); `host_port!(port, "name")`
  names a port. The dashboard's link to the file tree is always right.
- xtask stops what it started on SIGINT, SIGTERM and SIGHUP (`stop.rs`:
  QEMU, vmnet-helper, its temp dirs; exit 128 + signal). Before, only
  Ctrl-C reached them (the terminal signals the process group), and a
  `kill` of xtask left QEMU and vmnet-helper running (holding a subnet).
- A kernel with ports is named after its program while it runs:
  `devserver-host.local` (`dns-sd -P`: multicast DNS, no root, nothing
  to set up; a second instance is `devserver-host-2.local`), and xtask
  prints its URLs with the name. Resolves in ~20 ms; the name is gone
  when xtask stops.
- npm through an HTTP mirror (prototype, `devserver`): instead of making
  npm's cache from the lockfile (`purebin_node::npm`), the kernel serves
  registry.npmjs.org's tarballs over plain HTTP in a `Net` of npm's own
  (`purebin_fetch::mirror`, `node.npm_registry()`), fetched by the
  downloads' curl and cached by URL; npm runs `npm ci --registry
  http://127.0.0.1:4873/` and checks every tarball against the lockfile.
  Package metadata gets a 404 (it changes over time); `npm ci` with a
  complete lockfile never asked for it (only the update notifier did:
  `--no-update-notifier`). The devserver test's output didn't change,
  nor its time with a warm cache (~7 s either way). The in-kernel
  listener (`Net::listen_in_kernel`) is back for it. `npm-install`
  still uses the lockfile's cache.
- The mirror everywhere: `npm-install` (`npm install`, not `ci`) uses
  it too, and asked for the three tarballs only (no metadata with a
  complete lockfile); its tree still matches Linux's. The npm cache made
  from a lockfile (`purebin_node::npm`, `node.npm_packages`, 342 lines)
  is gone, and `purebin-node` no longer needs serde.
- npm's cache is throwaway: each run of a Node program in the
  `devserver` scenario starts with its root as the harness set it up
  (mount points too, through `FileSystem::mount_point`). Before, `/tmp/npm-cache` survived reruns:
  a hidden input of a cached action, keyed only by what npm read of
  `/app`. Now a rerun fetches every tarball from the mirror again (7
  mirror requests instead of 3 in the test); measured cost with the
  mirror warm: +80 ms on a 2-package rerun, +250 ms on a 3-package one
  (npm runs take ~1 s).
- A program's root is fresh at every run (no exceptions): `Program::restart`
  calls the new `Subsystem::run_starting` hook (not for spawns or
  execs), and `Files` puts its root `Ram` back as set up (the harness's
  entries, one per path, and mount points). What a run passes on is an
  output the next starts from: `Output::start_from(input)` starts each
  run's tree as a copy-on-write copy of `input`'s published tree
  (`Ram::copy_of`, sharing bytes); `input` may be the output itself.
  `programs/git-clone`'s `/repo` and `/copy` work that way (the hook
  moved to `/hooks`, `core.hooksPath`), and so does `programs/restart`'s
  counter. `purebin-git`'s stdout file moved from the root to a `/out`
  of its own, and its clone's bytes are copied (the root's are freed at
  the next run). Every use of a surviving root was one of these.
- A run is one record (`sys::run::Run`: state, terminal output, what
  started it, from the cache or not; `Runs` keeps a program's last one
  from `Subsystem` hooks: `run_starting`, now also at boot,
  `program_exited`, and the new `program_wrote`, which replaces the
  console tap). Rules expose `last_run()`, and the dashboard shows only
  that. The action cache stores the exit status and terminal output in
  its records (`cache::Record`) and a hit restores the run
  (`Runs::restored`). Before, the dashboard asked the program for its
  status and kept the terminal output itself, so a cache hit showed the
  last real run (e.g. a failed run's error). Code: +61 lines (+77
  `run.rs`, +23 the cache's record, +10 the hook; -35 dashboard, -16
  console tap); the added part is the status and output the cache
  didn't store before.
- Runs end in a result or are aborted. An exit with any status is the
  run's result: the action cache stores it (status, terminal output,
  the tree it wrote) and a hit restores it; the tree is published if
  the output's rule says so for that status (`Output::publishes_on`).
  `Program::abort(why)` ends a run the kernel couldn't give an input:
  the mirror's failed fetch (it aborts the run of the program that
  connected: connections now know their client) and the RAM limit for
  files (was UNSUPPORTED). Aborted runs aren't stored; `Rerun` and
  `Cached` retry them after 5 s, doubling up to a minute
  (`Runs::retry_due`). Without a rule, the kernel exits with 104. The
  devserver test now has a failing npm run, a hit, and the failure
  restored from the cache (npm doesn't run). Checked by hand: a mirror
  pointed at a missing path aborted npm's runs and retried them. Code:
  +83 lines (16,691 to 16,774; 15 of them the test's new steps).
- Design: trees and runs (since in `sys::fs`'s docs). The writable file system does four jobs
  (input, scratch, output, state for the next run), each with its own
  rule, and the bugs were between them (an action could write its own
  input). Instead: trees are values; a run sees inputs (snapshots, read
  only) and writes one private layer; outputs are paths of the layer's
  view; the next run continues by mounting an output as an input;
  inputs are pinned or tracked by kind of source. Five migration steps.
- Trees, step 1: `sys::fs::Source` (a tree the harness builds;
  programs can't write it) and per-run views: `Files::mount` gives a
  program one snapshot per run of anything that changes (a `Source`, an
  output's reader), read-only; `Reads` compare with the latest state.
  `Files::mount_live` for the file tree program. The devserver app is a
  `Source`, which closes the hole where npm could write its own input.
  Code: +125 lines (95 of them `fs/source.rs`); later steps remove the
  root reset, `start_from` and the writer.
- Trees, step 2: a program's root is a layer, a fresh copy of
  the harness's `Ram` for each run (`Ram::view`; entries share bytes
  until written). Replaces the root reset (setup log, replay). The
  harness reads what a run wrote in `root.view()` (git-clone's hook
  output, `purebin-git`'s clone, the downloads' files). First built as
  an overlay over the base (whiteouts, merged listings): 298 lines; the
  copy needs none of it. Checked with real fetches and a real clone
  (cache keys changed for one run). Code: -9 lines.
- Trees, step 3: `files.output(path, out)`. The program whose
  `Files` has an output is its producer; `Output::new(publish)` takes
  no program, and `new_later`/`produced_by` are gone. Processes it
  starts write the same tree, but only the program's own exit ends the
  run (`Program::is_spawned`). `Files` starts and ends the output's
  runs. An output path under an input (npm's lockfile) waits for step
  5. Code: +2 lines.
- Trees, step 4: inputs are tracked by kind. A `Source`, an
  output's reader, a host directory and `purebin-map`'s input are
  `tracked`; `Files` records the reads of each such mount
  (`files.inputs()`). `files.track` is gone: rules take a program's
  `Files` (`rerun::when_changed(p, files)`, `cache.action(name, p,
  files, out)`), so a harness can't forget an input, and a cached action
  refuses a `Generated` mount. Code: +43 lines.
- Trees, step 5: npm may install packages the lockfile doesn't
  pin. The mirror serves other paths than tarballs from a snapshot
  labelled in code (`Mirror::snapshot(label)`: cached by label and URL,
  frozen when first fetched); `node.npm_registry_unpinned(label)`. The
  devserver scenario takes `Lockfile::Complete` (`npm ci`, the test) or
  `Lockfile::Unpinned(label)` (`npm install --no-save`,
  `devserver-host`). Checked live: `semver` added to `package.json`
  alone installed, the lockfile untouched. The cache action is named
  `npm` now. The rewritten lockfile as an output waits (needs a
  writable per-run `/app`; a host directory there). Code: +24 lines.
- A simplification pass over the trees, runs and rules code (-85 code
  lines): `Output` is itself the consumers' read-only view (`reader()`
  gone), one `publish` for a run and a cache hit, no `unpublished` or
  `published_at`; `FileSystem::changes` and `next_run` merged into
  `snapshot` and `new_run`; the read-only delegation macro shared by
  `Source`, its per-run view and `Output`; `Runs::due` decides when
  `Rerun` and `Cached` run again (a changed read, or an aborted run's
  retry); `Files` clears its inputs' reads at each run and records a
  mount's reads when it's made (no search, no `track`); `Rerun`'s
  duplicate methods and `Source`'s unused `dir`/`executable` gone.
- xtask uses the host's hypervisor by default where there is one (macOS
  on Apple Silicon, `kern.hv_support`), else emulates; `--emulate` asks
  for emulation, `--accel` insists on HVF. Measured before: the suite
  took 19.6 s accelerated, 80.9 s emulated (33 tests); six tests running
  programs from the Nix store take most of it (each boot unpacks the
  closure: ~1 s accelerated, ~10 s emulated), git-clone also ~2 s on
  GitHub.
- `xtask test` runs tests in parallel: it builds every kernel first, then
  boots up to 8 at once (each its own QEMU, temp dir and cache) and
  prints results in name order. Temporary files next to the shared cache
  got unique names (they were named after the process only). The suite:
  ~11 s accelerated (was ~31 s), ~84 s emulated (was ~157 s); now
  bounded by `devserver` (10 s and 76 s on its own). Passed four runs in
  a row.
- `Ram` lookups were a linear scan of the whole table (`Table::find`),
  and so was finding a free slot for a new entry. Measured in the
  devserver test: 400,000 lookups took 4.5 s of an 8.8 s run (366
  million entries compared; the Nix store tree is large, and Node looks
  up thousands of paths per run). Now an index by path and a free list:
  `devserver` 10 s -> 3.5 s (store unpack 1.1 s -> 0.27 s, each npm run
  ~1.15 s -> ~0.4 s), the suite 11 s -> 6.3 s, emulated 84 s -> 32 s.
  The longest test is now `git-clone` (~4 s, mostly GitHub).
- Programs are told the CPU's features: `AT_HWCAP` and `AT_HWCAP2` are
  derived from the ID registers at each program start, as Linux does
  (`arch::hwcaps`), instead of a fixed Cortex-A72 list. Emulated it's
  the same (`0xfb`); under the hypervisor an M-series CPU gives
  `0x2fb3f7fb`/`0x6181` (LSE atomics, JSCVT, LRCPC, dot product, SHA-512,
  SHA-3, BF16, I8MM, ...). Left out: what needs the kernel (SVE, SME,
  pointer authentication, BTI, MTE, the event stream, `CPUID`) and RNDR.
  The fetcher's `OPENSSL_armcap` follows. Not measured.
- Timer preemption. `irq.rs`: QEMU's GICv3 (xtask asks for
  `gic-version=3` in both modes; emulated, QEMU would pick v2) and the
  EL1 virtual timer (interrupt 27). The scheduler arms the timer whenever
  there's more than one thread, for the end of the running thread's slice
  or a sleeping thread's deadline; the interrupt (taken only from
  programs: the kernel runs masked) wakes due threads, polls devices if
  due and switches like the end of a syscall (`thread::preempt`). New
  test `programs/spin`: two threads waiting for each other by spinning on
  a flag (it hangs without the timer: checked). Node now runs without
  `--single-threaded`: V8's JIT loop of 10^8 iterations takes 128 ms
  instead of 425 ms; its threads needed `sched_getparam`,
  `sched_getscheduler` (new ready-made handlers), `sched_yield` and
  `sched_getaffinity` in `node.register`. The suite: ~7 s (was ~6.3 s;
  `devserver` 3.5 s -> 4 s). An emulated suite run failed once in
  edgecases (timing margins, under eight emulated VMs at once); not
  reproduced in 70 more runs.
- Start signals in one place. `StartSignal` is just `ready()`: the
  kernel, when idle, starts the waiting programs whose signals are all
  ready (`kernel::start_ready`), instead of each signal keeping its own
  list of waiting programs and starting them (`Output`, `Archive`,
  `Closure`, `Checkout`, `Map`, git-clone's `Show`). `p.start_later()`
  replaces the signals that never came (`Held` twice, devserver's
  `Never`); `restart()` starts a waiting program too, so the
  `if is_waiting { start } else { restart }` copies went. Programs those
  signals started at once now start at the next idle moment, as
  `Output`'s always did. Code: -88 lines (from a code review).
- One swap-in file system. `sys::fs::Swap<T>` (`fs/swap.rs`): a tree
  shown through another that code swaps (`get`/`set`), made
  `writable`, `input` (read-only, tracked) or `pinned` (read-only,
  untracked). It replaces three copies of the forwarding: `Output`'s
  `Writer` (the producer's view is now the `Swap` holding the run's
  tree), `purebin-map`'s `View` and the downloads' `Later` (archives,
  the Nix store, git checkouts). `Source`, `PerRun` and the `Output`
  reader stay on `read_only_through!` (their hooks differ); `StoreDir`
  is a subdirectory, not a swap. Code: -75 lines (from a code review).
- `FileSystem` loses three hooks that `Files` sent to what it made
  itself: `new_run` (it now refills the root's layer and resets its
  per-run views directly), `mount_point` (it makes the directory in the
  layer's base itself) and `latest` (`Reads` is given what a per-run
  view shows). `as_root` returns the layer as a `Ram`. The source's own
  answers (`tracked`, `made_at_open`, `snapshot`) stay on the trait, by
  design (trees, step 4). Code: +8 lines (estimated -15 to -25: the
  typed references `Files` now holds cost about what the hooks did).
- Subsystem instances belong to their program from construction.
  `Fds::new(p)` (every harness changed) puts the table, and `Files` on
  it, into `p`'s own list (`kernel::register_subsystem_for`), as spawned
  processes' instances already were: only `p`'s hooks reach them, so
  the owner filters (`owned_by`, `unowned`) and the lazy `claim` at the
  first syscall went; the check that two programs don't share a table
  stays (`Fds::check`). The summary and the exit reach every program's
  own instances (`kernel::all_subsystems`). Fixes a bug: a program
  that only had cache hits never made a syscall, so its `Files` took
  every other program's start for its own and cleared its read sets;
  an edit of its inputs then never reran it. New test
  `programs/cache-hits` (failed before: 1 hit instead of 2). Code: -5
  lines, not counting the test (from a code review).
- A program and the processes it starts share one `Files`
  (`sys::fs::Namespace`: the root and its mounts made once,
  `ns.files(fds)` in every setup function): one mount table, the same
  per-run snapshots (the shortcut that a child might see a later one
  is gone), one read set and the same outputs. Each process opens into
  its own descriptor table (`Files` finds the caller's) and keeps its
  working directory, now only in the kernel (`Program::cwd`; a restart
  goes back to the root), so `Files`' two copies of it went. A child's
  own process list gets a forwarder so its loader still finds
  `PT_INTERP`. Fixes a bug: what a child read never reached the
  program's rerun rule or action-cache key, so an edit only a child had
  read didn't rerun the program (and the cache could answer with a stale
  output). New test `programs/child-reads` (failed before: 0 restarts
  instead of 1). git-clone and purebin-git use it. Code: +68 lines, not
  counting the test (estimated -10 to +20: `Namespace` and the loader
  forwarder cost more than the duplicated cwd saved) (from a code review).
- Binaries named by path. `k.program_at(path, argv)` and
  `k.template_at(name, path)` (`procs.program_at`, `procs.template_at`):
  the binary is the file at `path` in the process's own files (through
  `Subsystem::file`, as the loader finds `PT_INTERP`), looked up at each
  start; a download is waited for like any input (`start_after`, which
  every caller already had). A run whose binary isn't there is aborted
  with a reason; an `execve` into such a template fails with `ENOENT`
  (it was a panic). `Closure::file("bin/git")` gives a store path.
  Gone: `program_later`, both `set_binary`, `start_requested`, and
  `Closure`'s `Target`, `binary_for`, `binary_for_template` and
  `deliver`. Also gone: `Archive` (a `.tar.gz` unpacked: no users since
  Node came from the Nix store; -480 lines, and the `miniz_oxide`
  dependency). Code: -36 lines besides `archive.rs` (estimated -60 to
  -90: the `_at` constructors and the lookup cost more than expected)
  (from a code review).
- The first template and program come from the page allocator like
  every other (`FIRST_TEMPLATE`/`FIRST_PROGRAM` were statics "so the
  heap isn't linked", but later ones never came from the heap, and the
  program list already uses the page allocator in every kernel;
  `hello-asm` still links no heap). Gone: the statics, the `const fn
  new()` copies of `TemplateState::init`/`ProgramState::init`,
  `Guarded::new` and the `index == 0` storage branches (pid 1 for the
  first program stays). Code: -57 lines (estimated -45 to -60) (from a
  code review).
- Cache records behind `Cache`. The `downloads/<key>` records (`blob
  <sha256>` for a download pinned by another hash, `tree <sha256>` for a
  git checkout) were written and parsed in `purebin-fetch` and
  `purebin-git` through the public 9P `client`; now
  `named_blob`/`put_named_blob` and `named_tree`/`put_named_tree` do it,
  `client` and `get_tree` are private, and both kinds are documented.
  `find_record` returns the record with its tree and skips one whose
  tree can't be read (before, a damaged tree made a miss even if a later
  record matched). Code: +26 lines (estimated -5 to +10: the four
  methods and their docs cost more than the callers saved) (from a code
  review).
- One tree walk and one whole-file read: `sys::fs::walk(fs, dir)`
  (every entry under a directory, path and node, sorted) and
  `sys::fs::read_all(fs, node)`, used by the cache's `put_tree` (its
  manifests are byte-for-byte the same), `purebin-map` (whose own copies
  went) and git's `take_clone`. Not `send_tree` (it walks through a
  program's mount table: IDEAS.md), not `contents_hash` (it streams an
  open file into the hash), not nix (a graph of store paths, not a
  tree). `put_tree` now reads a file to its end instead of once for its
  size. Code: -17 lines (estimated -15 to -25) (from a code review).
- Records for xtask share their helpers. Kernel side:
  `purebin::record!(section, Type, value)` declares one (the
  `link_section` and the reason for no `#[used]`, once), and
  `purebin::record` fills and reads NUL-padded fields (`padded`,
  `unpadded`) and derives names (`hashed_name`: the host dirs' 9P tags,
  the cache's key); the seven kinds use them. xtask: `Records` reads the
  image and its `.purebin_*` sections once per boot (each parser read
  and parsed the ELF itself, eight times in all), and `field` trims a
  NUL-padded string. The sections stay one per kind, typed: the kernel
  uses the records as handles (`Host::open(host_dir!(..))`). Code: -34
  lines (estimated -50 to -70: `Records` with its docs cost more than
  the parsers' repeated ELF reading saved) (from a code review).
- Five small repetitions (from a code review): `handler!` makes a
  subsystem handler's bound method itself (`this: &Type` with a plain
  type name; the 58 one-line `fn read(&'static self) -> impl HandlerFn`
  wrappers went, and the methods now carry the handler's docs; -58
  lines); `newfstatat` and `statx` share `Files::stat_at` (-3); the three
  thread spawns share `thread::new_thread` (-13); `preempt` and `pick`
  share `wake_expired` (-1); the three run-time setups share
  `kernel::set_up` (0). In all -75 lines (estimated -80). purebin-map's
  `Run`/`Runs`/`State` keep their names (private, or the mapping
  closure's argument).
- `purebin-map` stores a run whatever its exit status (a failure is a
  result, as `sys::run` and `cache.action` already had it): before, a
  failing mapped run ran again on every boot. A hit on a failed record
  fails the run again without the tool. A run the kernel aborts now
  finishes as failed (not stored) instead of holding its worker forever
  and keeping the map from settling (checked by hand: no test aborts a
  tool). `programs/codegen` gained two steps (failed before: gen ran
  9x, 2 hits, instead of 8x, 3). Code: +18 lines (estimated +15) (from
  a code review).
- How a run ended is one value: `Program::ended() -> Option<Ended>`,
  `Ended::Exited(status)` or `Ended::Aborted(why)`; `exit_status()` and
  `aborted()` went, so code waiting for a run must say what an abort
  does (the compiler lists every caller). That found four places where
  an aborted run (RAM running out) never ended: `wait4` (the parent of
  an aborted child waited forever; now it sees signal 9, as Linux
  reports a process the kernel killed), the downloads' fetcher (its
  files never failed; now what it wrote whole is kept, the rest fails),
  `purebin-git` (the checkout never failed; now it fails with the reason
  and the next one goes on) and git-clone's harness. And
  `Ram::ram_limit(bytes)`: a file system that fails writes past a limit
  as when RAM runs out, so a test can abort a run. New test
  `programs/aborted-child` (deadlocked before: the parent in `wait4`).
  Git's abort checked by hand (a limit on its stdout's file system with
  `rev=main`); the downloads' not checked (every download a test needs
  is cached). Code: +66 lines (estimated about +15 for `Ended` and the
  fixes; `ram_limit` added ~20, the matches more than expected) (from a
  code review).
- A map's reader is a snapshot per run, as an `Output`'s is: a program
  that mounted it saw a new tree mid-run when the map published again
  (it was a `Swap::input`, which has no snapshot). `Swap::published`:
  read-only and tracked, for trees that never change once set, whose
  `snapshot()` is the tree shown now; Map's published trees are built
  fresh and never changed, so its reader is one. `Swap::input` stays for
  Map's own input (a harness may edit that `Ram` in place; Map reruns a
  run whose reads changed meanwhile). "A program never sees a tree
  change" now holds for every tracked mount but host directories. New
  test `programs/map-snapshot` (failed before: `b.h` from the new tree).
  Code: +19 lines (estimated ~+10: storing how to show a `T` as a file
  system took a field and an impl of its own) (from a code review).
- A git checkout's tree is a tracked input (`Swap::published`: read-only,
  one snapshot per run), not pinned: its commit can come from a branch
  resolved at boot or from a kernel argument, neither part of the
  kernel image, so a cached action reading it had a key without the
  commit and could return another commit's output. New test
  `programs/checkout-key` (two commits, one cached action; failed
  before: the second was the first's cache hit). Code: 1 line, plus
  docs (from a code review).
- Input kinds instead of tracked or pinned: `FileSystem::kind()` is
  `Kind::Fixed` (bytes in the kernel image, or a run's own: `Ram`,
  `ReadOnly`, `Dev`, a writable `Swap`), `Kind::Named(id)`
  (content-addressed: the Nix store, recorded by name only, with the
  tree's identity for a tree inside a store path) or `Kind::Tracked`,
  the default: a file system that forgets its kind costs hashing, never
  a wrong cache hit. `Swap::pinned` went (its last user was the store,
  now `Swap::named`). Fixes a case of the checkout bug that remained:
  npm's tree from two Node versions mounted at the same path looked the
  same to a cache key (pinned, untracked), so an action over one could
  return the other's output when the version is a kernel argument. New
  test `programs/store-key` (failed before: Node 24's npm reported as
  Node 26's 11.20.0). Code: +59 lines (estimated 30 to 40: the
  identity entry for trees inside a store path wasn't in the estimate)
  (from a code review).
- A cached action decides once its program's other inputs are there:
  `Cached` waits until every other start signal of its program is ready
  (`Program::ready_but`) before looking for a record. Before, it
  decided at the first idle moment, while e.g. git still resolved a
  branch: against an empty tree, so a miss (the action ran again
  although a record matched), or in theory a hit against the empty
  tree. `programs/checkout-key` gained a run over the branch master
  (failed before: it ran instead of being a's cache hit). Code: +14
  lines (from a code review).
- One key for cached runs: `cache.key(name, argv, env)` gives a
  `cache::Key` (with the kernel image and the kernel arguments given),
  whose `lookup(reads)` finds a stored run whose read sets all hold and
  whose `store(ended, output, reads, terminal)` stores any exit and no
  abort. `cache.action` (`Cached`) and `purebin-map` both use it instead
  of keeping their own rules, which had drifted: `Cached`'s key had no
  argv (two programs under one action name with different argv shared
  runs; new test `programs/argv-key`, failed before: b was a's hit), and
  Map recorded only its input's reads, taken before the tool's setup
  (an input the setup mounted was in no key and its edits ran nothing:
  new test `programs/map-mounts`, failed before). Map's other inputs are
  now given with `Map::mount`; a setup that mounts one panics. Kernel
  arguments are part of every key unless declared `kernel_arg!("rev",
  tracked)` (a value that reaches actions only through tracked inputs;
  `git-tree`'s `rev`): checked by hand with `xtask run` (a new value
  missed, the same hit; tracked, a new value hit), since `xtask test`
  passes none. Code: +120 lines (estimated 60 to 100 touched, shrinking
  a little: `Map::mount` with its checks, and `tracked` arguments, cost
  more than the two copies' removed key and store code) (from a code
  review).
- `Subsystem::released`: the core tells a process's own instances when
  it lets them go, at an `execve` (after the new image's setup, so its
  instances could inherit) and at `Program::release`. Not
  `program_exited`: an `execve` isn't an exit (calling that would
  publish outputs, end the rule's run and wake a waiting parent). `Fds`
  closes its table there; the hand-written `close_all` in `sys::spawn`
  went. Code: +16 lines (estimated ~+5: copying the old list out of the
  state and calling it after the setup) (from a code review).
- Design: running on demand (since in `kernel::Node`'s docs). Today work is pushed:
  everything runs at boot and again whenever something it read changed,
  decided by six polling loops coordinated by start signals and
  registration order (the source of several bugs this review fixed).
  The design pulls it: values (leaves, cached actions, maps) are
  computed only when a goal needs them; changes invalidate through the
  recorded reads instead of triggering runs; one scheduler evaluates
  the goals. Four steps; the first (dependencies from mounts, so
  `start_after` next to a mount goes) is worth doing on its own.
- Running on demand, step 1, dependencies from mounts: a value produced at
  run time says what makes it ready (`FileSystem::ready_signal`: an
  `Output` itself, a map's reader and a checkout's tree through
  `Swap::ready_when`, a store path's tree its closure), and
  `Files::mount` at setup holds the program on it. The `start_after`
  next to a mount went from `cache-hits`, `checkout-key`, `devserver`,
  `map-snapshot` and `store-key` (four failed without it before;
  `store-key` passed by luck of order). `start_after` stays for what
  isn't one mounted value: the whole Nix store (`nix-hello`,
  `git-clone`, `Node::program`). Only at setup: a process made at run
  time (a map's run, a spawned child) starts when it's made. Code: +38
  lines (from the design).
- Running on demand, step 2, lazy producers: `StartSignal::demand`. A
  program is a goal unless it produces a value (`Program::on_demand`:
  a cached action's program); at boot the kernel demands what goals
  wait for and mount. Demand flows: an `Output` to its producer
  (`produced_by`), a cached action to its program's needs, a map to its
  input and mounts, a store path to its fetch, a checkout to git.
  `Cached`, `Map` and `Git` act only on what was demanded, and
  `nix.closure()` no longer fetches at once (git's 57 MB closure isn't
  fetched when every checkout is cached; `git-tree` fetches no store
  path at all now). Harness code that reads a result outside a mount
  demands it (`.demand()`: seven test drivers). New test
  `programs/lazy` (failed before: an unused map ran, an unmounted store
  path was fetched). Demand is sticky: once needed, a producer stays
  needed (step 3 and 4 refine that). Code: +118 lines in the crates,
  plus a line or two per driver.
- Running on demand, step 3, invalidation from leaves, with versions
  instead of the reverse edges the design first had: a file system says
  a version that grows with every change (`FileSystem::version`: `Ram`
  counts its mutations, `Source` its edits, `Output` its publishes,
  `Swap` its swaps plus its tree's, a store path's tree the store's;
  none for a host directory). `Reads::changed` re-reads what was
  observed only when the version moved since it last found everything
  as observed, and `Map` fingerprints its inputs only when their
  versions moved. New test `programs/idle-checks` (failed before: 30
  idle checks with nothing changed re-read the program's reads 30
  times; now once). The polling loops stay until step 4, at the cost of
  a comparison per input. Code: +91 lines.
- Running on demand, step 4, drivers: `Kernel::when_settled(f)`, called
  when the kernel is settled (no thread can run, no program can start,
  no subsystem has anything to do), whatever the registration order.
  The twelve test drivers that relied on being registered last moved
  to it; `git-clone`'s keeps a subsystem only for `keeps_alive`.
  `programs/child-reads` now registers its driver before its rule
  (failed as a subsystem: it acted before the rule restarted the
  parent). The rest of step 4 (one scheduler, goal kinds) is left until
  something needs it: the loops are already demand-gated and cheap.
- Running on demand, step 4, the graph and the scheduler: `kernel::Node`
  (`current`, `inputs`, `advance`, `waits_outside`) replaces
  `StartSignal`. Goals are nodes made goals (`kernel::goal`: rerun
  rules, what drivers read) and every non-producer program (what it
  waits for). When no thread can run, the scheduler walks from the goals
  (a fixed table: `hello-asm` still links no heap) and takes one step:
  the first needed node that isn't current while its inputs are
  advances, else waiting goal programs start. `Cached`, `Map` and
  `Rerun` became nodes (their idle loops went; a cached action starts
  its program itself, so `ready_but` went); `Checkout` and `Closure` are
  nodes handing work to git and the store; `demand()` and the producers'
  `keeps_alive` went (a needed node's `waits_outside` instead). One step
  per pass, as the old loops did: advancing every node in one pass made
  two identical cached actions both miss (`cache-hits` failed until
  then). Code: +81 lines.
- The rerun rule and the cached action are one node: `sys::rerun::Action`,
  a program kept current (run when needed, again when what it read
  changed, also mid-run), answered from a `Memo` when it has one.
  `cache.action` builds one with the action cache's memo (looking up and
  storing by `cache::Key`); `rerun::when_changed` builds one without and
  makes it a goal. `Cached`, `Rerun` and their two phase machines went.
  Both start their program themselves (a rule's program isn't started at
  boot by the kernel any more); a cached action's input changing while
  it runs restarts the run instead of storing a stale one first.
  Code: +3 lines in the crates (estimated a few dozen fewer: the one
  node documents both uses and the `Memo` trait, about what the two
  copies cost); one concept and one phase machine fewer.
- Cleanups after the scheduler: `Git::keeps_alive` went (a checkout's
  `waits_outside` says the same), and so did `git-clone`'s `Show`
  subsystem (its keep-alive is its node's `waits_outside` now); `Runs`
  folded into `Action`, its only user (the last run, the next run's
  cause, the abort backoff; `Action` answers the program's hooks), which
  also ends the name clash with `purebin-map`'s `Runs`; stale passages
  in `WRITING_A_KERNEL.md` (acting from a subsystem's `idle`; signals
  "ready") and five stale `IDEAS.md` entries (`pipe2`, cheaper change
  checks narrowed to host directories, the persistent cache, the two
  archive entries, `miniz_oxide`'s stack). Code: -38 lines.
- `docs/PROCESSES.md` went: what the code didn't say yet moved next to
  it (why exec and not library loading is the harness's decision,
  looking before exec and the shortcuts into `sys::spawn`'s docs; why
  git and not gix into `purebin_git`'s), the deferred designs (cached
  exec answers, corrected for today's cache: any exit stored, children
  inheriting the working directory, the image in `cache::Key`;
  emulated programs, copy-on-write `fork`, a refused exec as a STOP)
  into `IDEAS.md`, and its history is here already.
- `docs/HW_ACCEL.md` went: what each mode offers (instruction tracing
  and `-icount` only emulated, the counter's frequency, each mode
  catching bugs the other doesn't) moved into xtask's module docs, the
  in-guest benchmark results into `programs/bench*/NOTES.md`; the rest
  was a snapshot of 8 tests and the default's history, which is here.
- `docs/TREES.md` went: its five steps were done and the code's docs
  describe them. The model's reasons moved into `sys::fs`'s module
  docs, why the layer is a copy into `ram.rs`, the host directory and
  one-file output points into `IDEAS.md`'s lockfile entry.
- `docs/DEMAND.md` went: its steps were built and `kernel.rs` documents
  the scheduler. The model (leaves and results, pulling, invalidation by
  versions, early cutoff, effects at the edges) moved onto `Node`'s
  docs; goal kinds, host directories checked once for all readers, the
  backoff in the scheduler and durability into `IDEAS.md`.
- `docs/SUBSYSTEMS.md` went: its eight steps were done and its examples
  showed an API long gone. Why instances and not singletons, and the
  layer rule moved into `purebin_posix`'s docs, why handlers are plain
  closures into `HandlerFn`'s. `fd.rs` still said close-on-exec never
  takes effect (one process); fixed.
