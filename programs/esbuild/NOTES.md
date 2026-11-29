# esbuild

Kernel for `bin/esbuild`: the esbuild bundler (v0.28.2, Go), bundling the
small TypeScript project in `files/` (TypeScript with an enum and an
interface, a directory import `./components` → `index.ts`, a JSON import,
and a CommonJS package found through `node_modules/tiny-format/package.json`).

argv: `esbuild src/main.ts --bundle --format=esm --outfile=out/bundle.js
--metafile=out/meta.json --log-level=warning`, no environment, cwd `/`.
stdout is empty and the exit code 0; the real check is `expected_files/`:
`/out/bundle.js` and `/out/meta.json`, byte for byte as esbuild-macOS
writes them in the project folder.

## Shortcuts taken

- **One CPU.** `sched_getaffinity` reports one CPU, so GOMAXPROCS is 1 and
  esbuild's parallel goroutines all run on one thread. The output doesn't
  depend on scheduling (esbuild's output is deterministic by design, and
  identical across 5 macOS runs on many cores).
- **Directories list in creation order** (Linux: hash order). esbuild
  stores entries in a map and looks names up, so order can't matter; the
  output is identical.
- **Parent directories are created on demand** (`mkdirat`, file creation;
  Linux would give `ENOENT`). esbuild uses `os.MkdirAll`, which creates
  parents itself first, so it never relies on this.
- **Signals are never delivered** (`rt_sigaction`, `rt_sigprocmask`,
  `sigaltstack` accepted and ignored). Go only needs them for preemption
  (dropped, `tgkill_drop_sigurg`) and crash handling.
- **Addresses are never reused** (`munmap` frees the pages' RAM;
  `madvise` is ignored). One bundle run uses a few MiB.
- **Nothing is a terminal** (`ioctl` → `ENOTTY`): esbuild checks stdin and
  stderr for colors and for reading stdin; neither applies.
- **Files are 0644, directories 0755, all root's** (`fstat`, `newfstatat`).
  esbuild only looks at the file type (regular vs. directory vs. symlink).
- `getcwd` is always `/`, which is where the expected output was produced
  (relative paths in `meta.json` are relative to the cwd).
- Not called in a normal run but registered for Go under contention:
  `sched_yield`, `tgkill`, `getpid`, `exit`; `epoll_pwait` (no timers fire
  before exit).

## Where the binary comes from

`user/build.sh`: `go install github.com/evanw/esbuild/cmd/esbuild@v0.28.2`
with `CGO_ENABLED=0 GOOS=linux GOARCH=arm64 -trimpath -ldflags=-w` (DWARF
dropped, symbols kept for crash reports). 11 MiB.
