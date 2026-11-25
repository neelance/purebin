# node

Kernel for Node.js 26.13.1 from nixpkgs (`nodejs-slim_26`,
aarch64-linux, dynamically linked against glibc from the Nix store):
`node --single-threaded -e "console.log(...)"`, with V8's JIT.
The first step towards `npm install` (see `docs/PLAN.md`).

`expected.txt` is the output of the same Node version (the official
`linux-arm64` build, which this kernel ran before) on a real Linux kernel
(7.1, arm64, Fedora CoreOS 44 in a Podman VM).

## What it takes

- Memory: the binary is 150 MB (114 MB of segments). It is embedded with
  `include_aligned!`, so its pages are mapped in place: 29,429 pages shared,
  70 copied on write; ~6 MiB of RAM beyond the kernel image.
- The program break stops below the device region at 128 MiB (the image
  ends at 113 MB); glibc's malloc then uses mmap.
- Threads: libuv's pool (glibc `clone3`); with `--single-threaded`, V8 has
  no workers of its own.
- libuv's event loop: epoll, an eventfd, `pipe2` pipes (non-blocking).

## The JIT, and why `--single-threaded`

V8's JIT works here unchanged: all pages are read/write/execute (so its
`mprotect` dance needs nothing), and EL0 may do the cache maintenance it
issues for new code. But by default V8 compiles optimized code on
background threads while the main thread keeps interpreting. Threads here
switch only at syscalls (no preemption), so a main thread that computes
without syscalls never lets the compiler thread run, and the optimized
code never arrives. Measured with an integer loop (10^8 iterations):

| | Linux (9 CPUs) | purebin `--accel` |
|---|---|---|
| `--jitless` | 0.89 s | 1.84 s (incl. ~0.6 s boot) |
| JIT, default | 0.04 s | 1.86 s: no faster, compiler starved |
| JIT, `--single-threaded` | | 1.04 s |

`--single-threaded` (a V8 flag Node accepts) makes V8 compile and collect
garbage on the main thread; outputs match Linux with and without it. The
real fix is timer preemption (`docs/IDEAS.md`). An allocation-heavy script
(300,000 objects through `JSON.stringify`) used 177 MiB of RAM with the
never-freeing `munmap`: V8 reuses its own pages enough at this size.

## Shortcuts taken

- `--single-threaded` (see above).
- `io_uring_setup` fails with `ENOSYS` (`sys::unavailable`): libuv falls
  back to epoll and its thread pool.
- `capget`: no capabilities, and real = effective ids, so Node trusts its
  environment variables (`sys::process::capget_none`).
- `/proc/self/exe` is a symbolic link to `/usr/bin/node` in the read-only
  root (`process.execPath`); the binary itself isn't there.
- `mprotect`, `munmap`, `madvise`, `prctl` are ignored: all pages stay
  accessible, memory is never freed, thread names aren't kept.
- `rseq` fails with `ENOSYS`; signals are never delivered.
- Node looks for `/proc/self/maps`, `/proc/self/cgroup`, `/proc/meminfo`,
  `/proc/version_signature` and `/etc/ssl/openssl.cnf`, and works without
  them (see the summary).

## Where the binaries come from

- Node and its whole closure (glibc, libstdc++, ICU, OpenSSL, ...; and
  npm for the other kernels) come from the Nix binary cache: two store
  paths pinned in `crates/purebin-node` (`V26`; `V22` and `V24` work too:
  `Node::v22(downloads)`; shared by all Node kernels;
  `purebin_fetch::nix`), every narinfo's signature and NAR's hash checked, fetched
  the first time and from the cache after that. The store is mounted at
  `/nix/store`; the binary names its loader and libraries there. Not on
  disk, so kernel reports have no symbols for Node's addresses.
