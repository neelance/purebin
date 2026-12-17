# gostuff

Kernel for `gostuff`, a static Go program (`CGO_ENABLED=0`, linux/arm64,
`user/main.go`): goroutines (a concurrent prime sieve, a worker pool),
channels, `sync.Mutex`, `sync.WaitGroup`, a 20 ms `time.After`, maps,
`sort.Slice` and panic/recover. Expected output is from the same source run
natively on macOS. The binary isn't in the repository: the kernel builds
it with Go from the Nix store, once (see "How it's built").

## How Go uses the kernel here

- **Threads.** `sched_getaffinity` reports the kernel's cores, so
  GOMAXPROCS is that many, and the runtime starts a thread per busy P
  besides sysmon (`clone`). They run on the cores at once; idle ones sleep
  in `futex`/`nanosleep`. Threads are switched at blocking syscalls and in
  10 ms slices by the timer while more are runnable than there are cores
  (`purebin_posix::thread`).
- **Files and epoll.** Go's `os` registers every descriptor it opens
  with epoll; a regular file gets `EPERM`, as on Linux, and Go then
  reads it directly.
- **The timer** is Go's network poller: `epoll_create1` + an `eventfd`, then
  `epoll_pwait` with a 15 ms timeout while every goroutine waits.
- **Memory.** Go reserves ~600 MiB of address space up front (`PROT_NONE`)
  and maps pieces later with `MAP_FIXED`; anonymous `mmap` is demand-zero,
  so only touched pages use RAM. Go first tries hint addresses (from
  `0xc000000000`); `mmap` ignores hints, Go `munmap`s and moves on.

## Shortcuts taken

- `munmap` frees the pages' RAM, but the addresses are never reused. The
  program touches only a few MiB; the unmapped ranges are failed
  address-hint reservations.
- `madvise` (`purebin_posix::mem::madvise`): `MADV_DONTNEED` frees the pages, which
  read as zero again (Go's scavenger reuses them as zeroed: ignoring it
  corrupted the go command that builds this program); huge-page hints do
  nothing.
- `prctl` does nothing: Go only names its mappings (`PR_SET_VMA`), which is
  cosmetic (`/proc/self/maps`).
- Signals: `rt_sigaction`, `rt_sigprocmask`, `sigaltstack` are accepted and
  ignored; no signal is ever delivered. This program never faults on purpose
  (the divide by zero is an explicit check on arm64, not a SIGFPE), so Go's
  signal handlers are never needed.
- `tgkill` drops `SIGURG` (Go's asynchronous preemption): the kernel
  preempts threads, but Go preempts a goroutine only with that signal or
  at a function call or channel operation, which every goroutine here
  reaches quickly. Not called in a normal run.
- So a goroutine in a tight loop without function calls would never yield
  the one P, exactly as with GOMAXPROCS=1 and async preemption disabled.
  This program has no such loop.
- `epoll_pwait`: when woken by an eventfd write it re-checks from scratch
  with the full timeout; Go wakes the poller only to make it re-check timers,
  so this can only lengthen a sleep that was already going to be cut short.
- `openat` of `/sys/kernel/mm/transparent_hugepage/hpage_pmd_size` and
  `/proc/self/cgroup` fail with `ENOENT`; Go falls back to defaults.
- `prlimit64` reports `RLIMIT_NOFILE` soft = hard = 64, so `os` doesn't try
  to raise it.
- `fcntl(F_GETFL)` reports fds 0-2 as blocking; Go then writes to stdout
  directly instead of through the poller.
- `clock_gettime` is a syscall here (no vDSO in the auxv), ~285 calls a run.

## How it's built

`user/main.go` and `go.mod` are built in the kernel, then run:

- **Go**: nixpkgs' store path (`/nix/store/aaa80c8sj82cqbjr0k185w3d793fk97z-go-1.27.4`,
  Hydra's `nixpkgs:unstable:go.aarch64-linux`, build 354496167), fetched
  with its closure by `purebin_fetch::nix` (234 MB unpacked: GOROOT holds
  the standard library's source).
- **The build** is a tool's run (`purebin_run::Tool`): `go -C /src build -o
  /out/gostuff .` on the store at `/nix/store` and the source at `/src`,
  in a root (mounted at `/`) (`/tmp`: `HOME`, `GOCACHE`, `GOPATH`, gone after the
  run). Its environment: `GOTOOLCHAIN=local`, `GOPROXY=off` (nothing is
  downloaded), `CGO_ENABLED=0`, `GOFLAGS=-trimpath -buildvcs=false`,
  `GOROOT` (the go binary is trimmed: it can't find it itself), `GOGC=25`
  (the compiler's heap). Telemetry is off through its config file in the
  root (mounted at `/`) (else the go command maps counter files and starts a
  sidecar).
- **Its tools**: the go command starts `compile`, `asm` and `link` from
  GOROOT's `pkg/tool/linux_arm64/` with vfork and `execve` (112 of them
  for this program: the standard library packages it imports, then the
  link). `purebin_posix::spawn::Processes` decides those execs (`on_exec` on the
  tool's program, adopted with `Processes::adopt`; each go process says
  it `started`); the tools share the go process's files
  (`Files::share`). The go command and the tools have tables of their
  own (`go_syscalls`, `tool_syscalls`, both on `purebin_posix::fs::go`).
- **gostuff** then runs from the run's output (`/build/gostuff`).

### Measured (2026-11-30, Apple Silicon)

| | accelerated | emulated |
|---|---|---|
| boot to the go command (fetch from the cache, unpack and check 280 MB) | 7.9 s | 123 s |
| the build (112 tool runs) and gostuff | 9.6 s | 112 s |
| the whole test, the build from the cache | 1.4 s | 1.6 s |

At least 608 MiB of the 1 GiB stayed free at each exec; 383 MiB in use
at the end.

**The build happens once.** The go tool's runs are keyed by a label
(`tool.identity("go build 2")`; 2 since its output is its layer's `/out`) instead of the kernel image, and the
cache keeps such records across `xtask test`s (`labelled/`): the first
test builds, later ones (and other kernels with the same tool, argv and
environment) take the binary from the cache, also after the harness
changed. The kernel log says which ("gostuff: built 1x, 0 cache hits"
or "built 0x, 1 cache hits"); the output is the same. On a hit Go's
closure isn't fetched at all: the record's reads of the store hold by
its identity (the pinned store path), and only a run that must execute
fetches its store inputs (the kernel then uses 9 MiB instead of 383).
Bump the label when what the kernel gives the go command or its
tools changes in a way that matters (its syscall tables, handlers it
relies on): a record from before would otherwise stand.

### What the kernel needed for it

- `madvise(MADV_DONTNEED)` that frees pages (Go's scavenger reuses them
  as zeroed; ignoring it corrupted the go command's heap):
  `purebin_posix::mem::madvise`, now in every table that had `madvise` ignored.
- The heap giving freed page blocks back, and program pages taken from
  freed runs: a decompressed NAR (234 MB here) stayed the heap's
  forever, leaving 215 MiB for programs.
- argv and envp of any length (a compile of `runtime` has ~200
  arguments; the initial stack allowed 64).
- Paths relative to a directory descriptor (`os.RemoveAll` of the work
  directory): an open file remembers the path it was opened at.
- Shared writable file mappings (the linker writes its output through
  one): a copy written back at `munmap` and `msync` (`fds.register_mmap(p)`).
- `flock` (`fds.flock()`: always granted).

### Shortcuts taken by the build

- `pidfd_open`, `waitid`, `copy_file_range`: `ENOSYS`; Go falls back to
  `wait4` and to reads and writes. `fallocate`: `EOPNOTSUPP`; the linker
  goes on.
- `utimensat` does nothing (file times aren't kept; the go command marks
  cache entries used); `fchmodat` does nothing.
- The build cache's lock is always granted (one go command).
- The tools share the files of the go command that started them (a
  child's are its parent's).
- Not called in a normal run but registered for Go under contention:
  `sched_yield`, `exit`.
