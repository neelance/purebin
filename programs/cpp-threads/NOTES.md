# cpp-threads

Kernel for `bin/cpp-threads`: a dynamically linked C++ program (glibc 2.43
from Fedora, LLVM's libc++ linked in by zig) using `std::thread`,
`std::mutex`, `std::condition_variable`, an exception carried from one
thread to another (`std::exception_ptr`) and `thread_local`. A stepping
stone to Node: glibc's own thread creation (`clone3`), TLS set up by its
dynamic loader, C++ unwinding.

`expected.txt` is the output of the same binary on a real Linux kernel
(7.1, arm64, a Podman VM with 9 CPUs), identical over three runs; the
output doesn't depend on timing:

```bash
podman machine start   # if it isn't running; `podman machine stop` afterwards
podman machine ssh 'd=$(mktemp -d) && cd $d && cat > ./cpp-threads && chmod +x ./cpp-threads && ./cpp-threads; cd / && rm -rf $d' < bin/cpp-threads
```

## Shortcuts taken

- `mprotect` and `madvise` are ignored: glibc protects thread stack guard
  pages (`mprotect`, and `madvise(MADV_GUARD_INSTALL)` in recent
  versions); here all pages stay accessible. `munmap` frees the pages'
  RAM, but the addresses are never reused (glibc frees cached stacks).
- Signals are never delivered: glibc's `pthread_create` installs a
  handler (for cancellation) and blocks all signals around `clone3`.
- `rseq` fails with `ENOSYS`; `set_robust_list` only checks its length.

## Things worth knowing

- Threads switch at blocking syscalls and after 10 ms slices; the
  workers are shorter than a slice, so they mostly run one after another
  (8 threads, 4 `futex` calls). The test checks that the
  results are right, not contention.
- glibc 2.34+ creates threads with `clone3` (`sys::thread::clone3`); it
  would fall back to `clone` on `ENOSYS`.

## Where the binaries come from

- `bin/cpp-threads`: `user/build.sh` (`zig c++ -target aarch64-linux-gnu.2.28`).
- `bin/lib/libpthread.so.0`: copied from the Podman VM
  (`glibc-2.43-8.fc44.aarch64`, SHA-256
  `0f71d137cbe5d41e372151ddc35936a954cabe5137a842815ad1563c7b8035ce`).
  The loader, `libc.so.6` and `libdl.so.2` are links to
  `programs/hello-glibc/bin/lib/` (same glibc).
