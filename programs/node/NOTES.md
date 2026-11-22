# node

Kernel for the official Node.js build (v26.13.1 LTS, `linux-arm64`,
dynamically linked against glibc): `node --single-threaded -e
"console.log(...)"`, with V8's JIT.
The first step towards `npm install` (see `docs/PLAN.md`).

`expected.txt` is the output of the same binary on a real Linux kernel
(7.1, arm64, Fedora CoreOS 44 in a Podman VM), with `libatomic.so.1` from
the package below next to it (CoreOS doesn't ship it):

```bash
podman machine ssh 'd=$(mktemp -d) && cd $d && cat > node && chmod +x node && LD_LIBRARY_PATH=. ./node --jitless -e "console.log(\"Hello from Node\", process.version, 6 * 7)"' < bin/node
# (copy bin/lib/libatomic.so.1 into the directory first)
```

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
- `readlinkat`: no symbolic links; `/proc/self/exe` names `/usr/bin/node`
  (`process.execPath`). A custom handler capturing `files`.
- `mprotect`, `munmap`, `madvise`, `prctl` are ignored: all pages stay
  accessible, memory is never freed, thread names aren't kept.
- `rseq` fails with `ENOSYS`; signals are never delivered.
- Node looks for `/proc/self/maps`, `/proc/self/cgroup`, `/proc/meminfo`,
  `/proc/version_signature` and `/etc/ssl/openssl.cnf`, and works without
  them (see the summary).

## Where the binaries come from

- `bin/node` and `bin/lib/libatomic.so.1`: `user/fetch.sh` downloads them
  with pinned SHA-256s (nodejs.org; Fedora 44's
  `libatomic-16.2.1-3.fc44.aarch64.rpm`, whose signature checked out with
  `rpm -K` in the VM).
- `bin/lib/libstdc++.so.6` (SHA-256 `567b8f4d…e5b5`) and
  `bin/lib/libgcc_s.so.1` (`02f0e27d…1b48`): copied from the Podman VM
  (`libstdc++-16.2.1-2.fc44`, `libgcc-16.2.1-2.fc44`).
- The loader, `libc`, `libm`, `libdl` and `libpthread` are links to
  `programs/hello-glibc/bin/lib/` and `programs/cpp-threads/bin/lib/`
  (same glibc 2.43).
