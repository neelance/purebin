# gostuff

Kernel for `bin/gostuff`, a static Go 1.27 program (`CGO_ENABLED=0`,
linux/arm64): goroutines (a concurrent prime sieve, a worker pool),
channels, `sync.Mutex`, `sync.WaitGroup`, a 20 ms `time.After`, maps,
`sort.Slice` and panic/recover. Expected output is from the same source run
natively on macOS.

## How Go uses the kernel here

- **Threads.** The runtime starts 2 extra OS threads (`clone`): sysmon and
  a spare M. With one CPU (`sched_getaffinity`), GOMAXPROCS is 1, so every
  goroutine runs on one thread; the others sleep in `futex`/`nanosleep`.
  Threads are switched at blocking syscalls and in 10 ms slices by the
  timer (`sys::thread`, see the guide's Threads section).
- **The timer** is Go's network poller: `epoll_create1` + an `eventfd`, then
  `epoll_pwait` with a 15 ms timeout while every goroutine waits.
- **Memory.** Go reserves ~600 MiB of address space up front (`PROT_NONE`)
  and maps pieces later with `MAP_FIXED`; anonymous `mmap` is demand-zero,
  so only touched pages use RAM. Go first tries 64 hint addresses above
  the 39-bit address space; `mmap` ignores hints, Go `munmap`s and moves on.

## Shortcuts taken

- `munmap` frees the pages' RAM, but the addresses are never reused. The
  program touches only a few MiB; the unmapped ranges are failed
  address-hint reservations.
- `madvise` (`sys::mem::madvise`): `MADV_DONTNEED` frees the pages, which
  read as zero again (Go's scavenger reuses them as zeroed: ignoring it
  corrupted a longer-running Go program, the go command in
  `programs/go-build`); huge-page hints do nothing.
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

## Where the binary comes from

`user/main.go`, built with `user/build.sh` (`CGO_ENABLED=0 GOOS=linux
GOARCH=arm64 go build -trimpath`, symbols kept).
