# cpp-threads

Kernel for `bin/cpp-threads`: a dynamically linked C++ program (nixpkgs'
glibc 2.44 from the Nix store, LLVM's libc++ linked in by zig) using `std::thread`,
`std::mutex`, `std::condition_variable`, an exception carried from one
thread to another (`std::exception_ptr`) and `thread_local`. A stepping
stone to Node: glibc's own thread creation (`clone3`), TLS set up by its
dynamic loader, C++ unwinding.

`expected.txt` is the output of the same binary on a real Linux kernel
(7.1, arm64, a Podman VM with 9 CPUs, Fedora's glibc 2.43), identical
over three runs; the output doesn't depend on timing:

```bash
podman machine start   # if it isn't running; `podman machine stop` afterwards
podman machine ssh 'd=$(mktemp -d) && cd $d && cat > ./cpp-threads && chmod +x ./cpp-threads && ./cpp-threads; cd / && rm -rf $d' < bin/cpp-threads
```

## Shortcuts taken

- `mprotect` and guard pages are ignored: glibc protects thread stack
  guard pages (`mprotect`, and `madvise(MADV_GUARD_INSTALL)` in recent
  versions); here all pages stay accessible (`purebin_posix::mem::madvise` only
  frees pages for `MADV_DONTNEED`/`MADV_FREE`). `munmap` frees the pages'
  RAM, but the addresses are never reused (glibc frees cached stacks).
- Signals are never delivered: glibc's `pthread_create` installs a
  handler (for cancellation) and blocks all signals around `clone3`.
- `rseq` fails with `ENOSYS`; `set_robust_list` only checks its length.

## Things worth knowing

- Threads switch at blocking syscalls and after 10 ms slices; the
  workers are shorter than a slice, so they mostly run one after another
  (8 threads, 4 `futex` calls). The test checks that the
  results are right, not contention.
- glibc 2.34+ creates threads with `clone3` (`purebin_posix::thread::clone3`); it
  would fall back to `clone` on `ENOSYS`.

## Where the binaries come from

- `bin/cpp-threads`: `user/build.sh` (`zig c++ -target aarch64-linux-gnu.2.28`).
- glibc: nixpkgs' store path, pinned as in `programs/hello-glibc` (its
  closure at `/nix/store`, its `lib/` at `/lib` for the program's
  `PT_INTERP`).
