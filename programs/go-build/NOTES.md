# go-build

Builds `programs/gostuff`'s source (`user/main.go`, `go.mod`) with Go
1.27.4 from the Nix store, inside the kernel, then runs the binary it
built. The output is gostuff's, then the build's exit status.

- **Go**: nixpkgs' store path (`/nix/store/aaa80c8sj82cqbjr0k185w3d793fk97z-go-1.27.4`,
  Hydra's `nixpkgs:unstable:go.aarch64-linux`, build 354496167), fetched
  with its closure by `purebin_fetch::nix` (234 MB unpacked: GOROOT holds
  the standard library's source).
- **The build** is a tool's run (`sys::run::Tool`): `go -C /src build -o
  /out/gostuff .` on the store at `/nix/store` and the source at `/src`,
  in a scratch root (`/tmp`: `HOME`, `GOCACHE`, `GOPATH`, gone after the
  run). Its environment: `GOTOOLCHAIN=local`, `GOPROXY=off` (nothing is
  downloaded), `CGO_ENABLED=0`, `GOFLAGS=-trimpath -buildvcs=false`,
  `GOROOT` (the go binary is trimmed: it can't find it itself), `GOGC=25`
  (the compiler's heap). Telemetry is off through its config file in the
  scratch root (else the go command maps counter files and starts a
  sidecar).
- **Its tools**: the go command starts `compile`, `asm` and `link` from
  GOROOT's `pkg/tool/linux_arm64/` with vfork and `execve` (112 of them
  for this program: the standard library packages it imports, then the
  link). `sys::spawn::Processes` decides those execs (`on_exec` on the
  tool's template, adopted with `Processes::adopt`; each go process says
  it `started`); the tools share the go process's files
  (`Files::share`). The go command and the tools have tables of their
  own (`go_syscalls`, `tool_syscalls`, both on `go_runtime`).
- **gostuff** then runs from the run's output (`/build/gostuff`), with
  gostuff's syscall table.

## Measured (2026-11-30, Apple Silicon)

| | accelerated | emulated |
|---|---|---|
| boot to the go command (fetch from the cache, unpack and check 280 MB) | 7.9 s | 123 s |
| the build (112 tool runs) and gostuff | 9.6 s | 112 s |
| the whole test, the build from the cache | 9.3 s | 105 s |

At least 608 MiB of the 1 GiB stayed free at each exec; 383 MiB in use
at the end.

**The build happens once.** The go tool's runs are keyed by a label
(`tool.identity("go build 1")`) instead of the kernel image, and the
cache keeps such records across `xtask test`s (`labelled/`): the first
test builds, later ones (and other kernels with the same tool, argv and
environment: gostuff's, next) take the binary from the cache, also
after the harness changed. The kernel log says which ("go-build: 1
executions, 0 cache hits" or "0 executions, 1 cache hits"); the output
is the same. Go's closure is still fetched and unpacked to check the
record's reads (its store path by name), which is what's left of the
time. Bump the label when what the kernel gives the go command or its
tools changes in a way that matters (its syscall tables, handlers it
relies on): a record from before would otherwise stand.

## What the kernel needed

- `madvise(MADV_DONTNEED)` that frees pages (Go's scavenger reuses them
  as zeroed; ignoring it corrupted the go command's heap):
  `sys::mem::madvise`, now in every table that had `madvise` ignored.
- The heap giving freed page blocks back, and program pages taken from
  freed runs: a decompressed NAR (234 MB here) stayed the heap's
  forever, leaving 215 MiB for programs.
- argv and envp of any length (a compile of `runtime` has ~200
  arguments; the initial stack allowed 64).
- Paths relative to a directory descriptor (`os.RemoveAll` of the work
  directory): an open file remembers the path it was opened at.
- Shared writable file mappings (the linker writes its output through
  one): a copy written back at `munmap` (`fds.munmap()`) and `msync`.
- `flock` (`fds.flock()`: always granted).

## Shortcuts taken

- `pidfd_open`, `waitid`, `copy_file_range`: `ENOSYS`; Go falls back to
  `wait4` and to reads and writes. `fallocate`: `EOPNOTSUPP`; the linker
  goes on.
- `utimensat` does nothing (file times aren't kept; the go command marks
  cache entries used); `fchmodat` does nothing.
- The build cache's lock is always granted (one go command).
- One execution at a time: the tools take the files of the go command
  whose execution is going on (`files_now`).
- Not called in a normal run but registered for Go under contention:
  `sched_yield`, `exit`.
