# hello-glibc

Kernel for `bin/hello-glibc`: a dynamically linked C program (glibc) that
uses printf, argv, an environment variable, malloc/free, libm through the
PLT, `dladdr`, and a `SIGCHLD` handler for a forked child. glibc gives the
handler no restorer, so it returns through the vDSO's
`__kernel_rt_sigreturn`, and its `backtrace` (libgcc_s, from the closure)
goes through `linux-vdso.so.1` to `main` (a dynamic symbol: `-rdynamic`). The kernel loads glibc's dynamic loader (the program's
`PT_INTERP`, `/lib/ld-linux-aarch64.so.1`), which opens and maps
`libm.so.6`, `libc.so.6` and `libdl.so.2`, as on Linux. glibc is
nixpkgs' 2.44 from the Nix store (`purebin_fetch::nix`): its closure at
`/nix/store` and its `lib/` at `/lib`. Its loader searches its own store
path for the libraries, so the last line says where `printf` came from:
`/nix/store/…-glibc-2.44-57/lib/libc.so.6`.

`expected.txt` is the output of the same binary on a real Linux kernel
(7.1, arm64, Fedora 44 in a Podman VM), run by its name (argv[0]
`hello-glibc`, as a tool's runs get it), except that last line (there
`/lib64/libc.so.6`, Fedora's glibc):

```bash
podman machine start   # if it isn't running; `podman machine stop` afterwards
podman machine ssh 'd=$(mktemp -d) && cd $d && cat > ./hello-glibc && chmod +x ./hello-glibc && PATH=$d:$PATH GREETING="hi there" hello-glibc one "two words"; cd / && rm -rf $d' < bin/hello-glibc
```

## Shortcuts taken

- `mprotect` is ignored: all pages stay RWX. The loader reserves each
  library's span, maps the segments over it, then unmaps the slack
  (`munmap` frees its RAM) and write-protects RELRO, which isn't enforced.
- `rseq` fails with `ENOSYS`, and `set_robust_list` only checks its length
  (one thread, no robust mutexes).
- `getrandom` is deterministic (glibc's malloc seeds its tcache with it).
- No `/etc/ld.so.cache`: the loader then searches its default
  directories, its store path's `lib/`, which is where the libraries are.

## Where the binaries come from

- `bin/hello-glibc`: `user/build.sh` (zig, linked against glibc 2.28, so
  it runs with any newer glibc).
- glibc: the harness pins nixpkgs' store path
  (`/nix/store/kv7zvami754wva4ddszyy5p5dnzxa9jd-glibc-2.44-57`, Hydra's
  `nixpkgs:unstable:glibc.aarch64-linux`, build 354492199);
  `purebin_fetch::nix` fetches its closure (glibc, libgcc, libidn2,
  libunistring) with every signature and hash checked. The loader and
  libc come from one store path, so they match.
