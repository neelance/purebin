# esbuild

Kernel for nixpkgs' esbuild bundler (v0.27.2, Go, from the Nix store),
bundling the
small TypeScript project in `files/` (TypeScript with an enum and an
interface, a directory import `./components` → `index.ts`, a JSON import,
and a CommonJS package found through `node_modules/tiny-format/package.json`).

argv: `esbuild src/main.ts --bundle --format=esm --outfile=out/bundle.js
--metafile=out/meta.json --log-level=warning`, no environment, cwd `/`.
stdout is empty and the exit code 0; the real check is `expected_files/`:
`/out/bundle.js` and `/out/meta.json`, byte for byte. They were written by
esbuild 0.28.2 on macOS in the project folder; with 0.27.2 they are this
kernel's output, which differs from 0.28.2's only in the `__commonJS`
helper (0.28 added a try/catch to it: 52 bytes) and the size `meta.json`
reports for the bundle. 0.27.2's own output on macOS wasn't compared.

## Shortcuts taken

- **All cores.** `sched_getaffinity` reports the kernel's cores, so
  esbuild's goroutines run in parallel. The output doesn't depend on
  scheduling (esbuild's output is deterministic by design, and identical
  across 5 macOS runs on many cores).
- **Directories list in creation order** (Linux: hash order). esbuild
  stores entries in a map and looks names up, so order can't matter; the
  output is identical.
- **Parent directories are created on demand** (`mkdirat`, file creation;
  Linux would give `ENOENT`). esbuild uses `os.MkdirAll`, which creates
  parents itself first, so it never relies on this.
- **`mprotect` is ignored** (all pages read/write/execute: glibc's loader
  protects RELRO and guard pages).
- `getrandom` is real randomness (esbuilds output doesn't depend on it); `rseq` is unavailable; `set_robust_list`
  only checks its length (glibc's start).
- **Signals are never delivered** (`rt_sigaction`, `rt_sigprocmask`,
  `sigaltstack` accepted and ignored). Go only needs them for preemption
  (dropped, `tgkill_drop_sigurg`) and crash handling.
- **Addresses are never reused** (`munmap`, and `madvise(MADV_DONTNEED)`
  from Go's scavenger, free the pages' RAM). One bundle run uses a few MiB.
- **Nothing is a terminal** (`ioctl` → `ENOTTY`): esbuild checks stdin and
  stderr for colors and for reading stdin; neither applies.
- **Files and directories are 0755, all root's** (`fstat`, `newfstatat`).
  esbuild only looks at the file type (regular vs. directory vs. symlink).
- `getcwd` is always `/`, which is where the expected output was produced
  (relative paths in `meta.json` are relative to the cwd).
- Not called in a normal run but registered for Go under contention:
  `sched_yield`, `tgkill`, `getpid`, `exit`; `epoll_pwait` (no timers fire
  before exit). Threads start through glibc (`pthread_create`, `clone3`):
  nixpkgs builds esbuild with cgo.

## Where the binary comes from

The Nix store: the harness pins nixpkgs' esbuild
(`/nix/store/4hb2gd628bhwjnl9ch773ajmxp5pq155-esbuild-0.27.2`, Hydra's
`nixpkgs:unstable:esbuild.aarch64-linux`, build 354486687), dynamically
linked against glibc. `purebin_fetch::nix` fetches its closure (esbuild,
glibc and what it needs, tzdata, mailcap, iana-etc) with every
signature and hash checked; it's mounted at `/nix/store`.
