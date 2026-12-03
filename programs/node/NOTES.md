# node

Kernel for Node.js 26.13.1 from nixpkgs (`nodejs-slim_26`,
aarch64-linux, dynamically linked against glibc from the Nix store):
`node -e "console.log(...)"`, with V8's JIT and its background threads;
then, once it ended (`purebin_machine::exit_code::phases`; each a tool's run,
the closure an input), `npm --version` on
it: npm 11.20.0 (the same nixpkgs' npm output), its ~2,000 files
read-only at `/usr/lib/node_modules/npm`, a root with `/root` it writes
over in its layer (Node writes its compile cache to `/tmp`). The first
steps towards `npm install`.

`expected.txt` is the output of the same Node and npm versions (the
official `linux-arm64` build, which this kernel ran before) on a real
Linux kernel (7.1, arm64, Fedora CoreOS 44 in a Podman VM), one after
the other.

## What it takes

- Memory: Node, glibc and its libraries come from the Nix store
  (`purebin_node`), unpacked into RAM with every ELF file on a page of its
  own, so their pages are mapped in place: one run showed 36,566 pages
  shared, 617 copied on write. The store's files are most of the ~600 MiB
  the kernel uses.
- The program break grows up to 64 MiB past the image; glibc's malloc
  then uses mmap.
- Threads: libuv's pool and V8's workers (glibc `clone3`), taking turns
  on the one CPU in 10 ms slices (the timer preempts).
- libuv's event loop: epoll, an eventfd, `pipe2` pipes (non-blocking).

## The JIT and V8's background threads

V8's JIT works here unchanged: all pages are read/write/execute (so its
`mprotect` dance needs nothing), and EL0 may do the cache maintenance it
issues for new code. V8 compiles optimized code on background threads
while the main thread keeps interpreting. Before the kernel had timer
preemption, threads switched only at syscalls, so a main thread that
computed without syscalls never let the compiler thread run, and the
optimized code never arrived. Measured with an integer loop (10^8
iterations):

| | Linux (9 CPUs) | purebin, no preemption | purebin, preemption (2026-11-26) |
|---|---|---|---|
| `--jitless` | 0.89 s | 1.84 s (incl. ~0.6 s boot) | |
| JIT, default | 0.04 s | 1.86 s: compiler starved | 128 ms (loop only) |
| JIT, `--single-threaded` | | 1.04 s | 425 ms (loop only) |

So the kernels no longer pass `--single-threaded` (a V8 flag that makes V8
compile and collect garbage on the main thread); outputs match Linux
with and without it. Natively on the Mac the same loop takes 117 ms and
459 ms. An allocation-heavy script
(300,000 objects through `JSON.stringify`) used 177 MiB of RAM, measured
when `munmap` didn't free yet: V8 reuses its own pages enough at this size.

## Shortcuts taken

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
- npm is `Node::npm_tool` without a registry (`Registry::NONE`). Its process also gets: `socket` fails with `EAFNOSUPPORT`
  (`purebin_posix::no_sockets`): no networking; `os.networkInterfaces()` sees none,
  and `npm --version` needs no network. `getppid` is 0 (no parent).
  `HOME=/root` and `PATH=/usr/bin` are its whole environment.

## Where the binaries come from

- Node and its whole closure (glibc, libstdc++, ICU, OpenSSL, ...; and
  npm) come from the Nix binary cache: two store
  paths pinned in `crates/purebin-node` (`V26`; `V22` and `V24` work too:
  `Node::v22(downloads)`; shared by all Node kernels;
  `purebin_fetch::nix`), every narinfo's signature and NAR's hash checked, fetched
  the first time and from the cache after that. The store is mounted at
  `/nix/store`; the binary names its loader and libraries there. Not on
  disk, so kernel reports have no symbols for Node's addresses.
