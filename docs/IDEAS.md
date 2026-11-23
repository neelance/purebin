# Ideas for later

Improvements we decided not to make yet, mostly from comparing purebin with
Fuchsia Starnix and gVisor (2026-11-22). The bugs that comparison found are
fixed and tested in `programs/edgecases`. These ideas add code, so do each
one when a program needs it, not before.

Reference paths are relative to the upstream repositories:
`fuchsia.googlesource.com/fuchsia` → `src/starnix/kernel/core/`, and
`github.com/google/gvisor` → `pkg/`.

## Files and descriptors

- **An open-file layer, before adding `dup`.** Both projects keep two
  levels: the fd table entry holds only {open file, fd flags}, and the
  offset and status flags (`O_APPEND`) live in a shared open-file object.
  See gVisor `sentry/kernel/fd_table.go` (`type descriptor struct`) and
  Starnix `vfs/fd_table.rs` (`FdTableEntry`) and `vfs/file_object.rs`
  (`offset`). Our `Fd::File { file, pos, access }` stores the offset in the
  descriptor, so a naive `dup` would give two fds separate offsets, and the
  bug would be silent. Needed for `dup`/`dup2`/`dup3` and
  `fcntl(F_DUPFD[_CLOEXEC])`: shell-style redirection, `fdopen(dup(fd))`,
  interpreters. dup3 semantics: gVisor `sentry/syscalls/linux/sys_file.go`
  (flags other than `O_CLOEXEC` are `EINVAL`; the target is closed
  silently). Size: M. Dup of stdin/stdout/stderr alone needs none of this.
- **Per-component path limit.** Linux limits each path component to 255
  bytes and the whole path to 4096; our `fs::MAX_PATH` (255) limits the
  whole normalized path, because `Path` is stored inline in every `File`.
  A long but valid path gets `ENAMETOOLONG`. Size: S, but costs RAM per file.
- **Reading strings from user memory a page at a time** instead of checking
  every byte (`Ctx::user_cstr`; Starnix `mm/memory_accessor.rs`). Speed only.

## Reading user memory safely

- **A `Plain` trait instead of `Copy`** for `Ctx::read_user` and
  `UserPtr<T>::read`. Starnix requires `FromBytes + IntoBytes + Immutable`
  (zerocopy) for this (`mm/memory_accessor.rs`). With only `Copy`, reading
  into a `bool` or an enum from arbitrary user bytes is undefined behavior.
  An `unsafe trait Plain` implemented for integers, arrays and our
  `#[repr(C)]` structs (`Stat`, `IoVec`, `PollFd`, `EpollEvent`, ...) fixes
  that. Size: S.

## Memory

- **A small region table instead of the demand-zero list.** `mmu.rs`'s
  `LazyRegions` can only merge ranges. A fixed array of
  `(start, end, kind)` with a split helper and an `is_free(range)` query
  would allow:
  - honoring `mmap` address hints (gVisor `sentry/mm/vma.go`
    `findAvailableLocked`);
  - a real `munmap` that lets later mappings reuse the range, zeroing only
    pages that were touched, so RAM is reused without a frame free list.
    zig's musl uses `mmap`/`munmap` for every malloc, so a program that
    allocates and frees 1 MiB buffers in a loop currently runs out of RAM
    after ~100 iterations;
  - enforced `PROT_NONE` guard pages (the next item).

  It would also replace the page-by-page loops in `mmap` (`MAP_FIXED`
  zeroing, the `MAP_FIXED_NOREPLACE` check) with range queries. Size: M.
- **Guard pages.** `PROT_NONE` ranges (thread stack guards, Go's
  reservations) as entries that `mmu::fault_in` refuses, so a stack
  overflow gets a fault report ("guard page: stack overflow?") instead of
  silently corrupting the neighbor. `mprotect(RW)` turns them back into
  normal memory. Needs the region table. Size: M.
- **`mremap` growth.** gVisor grows in place first, and when it has to
  move, it moves page mappings instead of copying data (`sentry/mm/syscalls.go`
  "Handle in-place growing", `movePMAsLocked`). Ours always maps a new region
  and copies, which faults in every untouched page of the old one and keeps
  both copies; bench-lua's growing tables pay ~3× the final size.
  - S: if the region is the last one allocated, just extend it (with or
    without `MREMAP_MAYMOVE`).
  - M: an `mmu::move_pages` that relinks page-table entries. This needs TLB
    invalidation (`tlbi vmalle1; dsb ish; isb`): `mmu::sync` has none
    because we never unmap today.

## Threads and blocking

- **Timer preemption.** With no timer interrupt, a thread that spins in
  user space waiting for another thread hangs the program, and the
  deadlock report doesn't catch it. Also, background threads only run when
  the running thread makes a syscall: V8 compiles optimized code on worker
  threads, which a computing main thread starves, so Node's JIT gave no
  speedup until `--single-threaded` (`programs/node/NOTES.md`). Needs the generic timer IRQ, a switch
  from the IRQ path (today only after a syscall), and care with the
  kernel-never-blocks rule. Size: L.
- **Signal delivery**, at least synchronous faults (Go turns a nil pointer
  dereference into a panic through SIGSEGV). About 150-200 lines:
  - an action table in `rt_sigaction`;
  - a per-thread `sigaltstack`;
  - in `trap.rs`, before the fault report: build a signal frame and enter
    the handler;
  - an `rt_sigreturn` handler that restores the registers the handler may
    have edited.

  Frame layout: gVisor `sentry/arch/signal_arm64.go` (siginfo, ucontext,
  mcontext with `fault_addr`, regs, sp, pc, pstate and a 528-byte
  `fpsimd_context`, which our `FpState` in `thread.rs` already matches,
  minus its header). Go installs handlers with
  `SA_SIGINFO|SA_ONSTACK|SA_RESTORER|SA_RESTART`. It checks it runs on its
  signal stack, and it decides nil-deref from `SEGV_MAPERR` and
  `fault_addr < 0x1000` (Go's `runtime/signal_unix.go`, `signal_arm64.go`).
  Size: M.
- **Report more than one CPU** (`sched_getaffinity`).
  Go sizes its thread pool from the CPU count, so with one
  CPU esbuild ran all its goroutines on one OS thread: the thread support
  hasn't been tested under real parallel load. Reporting e.g. 4 CPUs would
  make Go run 4 threads that take turns on our one core (cooperatively;
  see "Timer preemption"). A test, not a speedup. Size: S.
- **Eventfd extras:** blocking reads (`ctx.block(ready_key(), None,
  OnWake::Restart)` when the counter is 0) and `EFD_SEMAPHORE` (read returns
  1 and decrements by 1; gVisor `sentry/fsimpl/eventfd/eventfd.go`). Both
  are UNSUPPORTED today. Size: S.
- **Real `EPOLLET`/`EPOLLONESHOT`** (we treat both as level-triggered).
  ONESHOT clears the interest's mask after reporting. ET reports once per
  change, e.g. a per-interest sequence number of the last eventfd write
  (gVisor `sentry/vfs/epoll.go`). Size: S.
- **`clock_nanosleep`**, including `TIMER_ABSTIME`, which fits our
  absolute-deadline model directly. musl uses it for clocks other than
  relative `CLOCK_REALTIME`. Size: S.
- **`ctx.block_until_ready(key, deadline)`**: a named shorthand for
  `OnWake::Restart`, now that restarts keep their deadline. It would be the
  one documented way to write a blocking read or poll. Size: S.

## Kernel robustness

- **A guard page below the kernel stack.** (Done: the one kernel stack
  is 256 KiB with a guard page.) The kernel stack was 64 KiB
  (`linker.ld`) with nothing below it but kernel data: an overflow
  silently overwrote the frame allocator's counter, so page tables were
  handed out again (found when a ~30 KB struct was built on the stack;
  QEMU's `-d int` showed the endless faults). Leaving the page below the
  stack unmapped would turn this into a fault at the overflowing access.
  Size: S.

## Node and npm

- **Node's JIT with V8's background threads** (without
  `--single-threaded`): needs timer preemption (above). The JIT itself
  works; a real `munmap` wasn't needed at the sizes tried (177 MiB for
  300,000 objects).
- **npm with install scripts** (packages that run `node-gyp` or shell
  scripts) need `fork`/`exec` (subsystems step 8, on hold).
- **npm online**: networking (a virtio-net driver, a TCP/IP stack, DNS).
- **More errnos in the summary**: its bitmask names errnos below 63 only
  (`EAFNOSUPPORT` shows as "other").
- **`/proc/self/maps`, `/proc/meminfo`**: Node looks for them and works
  without; a generated file system could provide them.
- **Demangling C++ names** in xtask's symbolizer (they're shown mangled).

## Several programs

- **`pipe2`**, so programs can make pipes themselves (with `fork`).
- **`k.exit_with(p)`**, if the last program's exit code isn't the right
  kernel exit code for some composition.
- **A fault in one program** ends the whole kernel today; it could end
  just that program (exit code 128 + signal), like `exit_group`.

## Outputs and re-runs

- **`Publish::Idle` and `Publish::Each`**: publish a background
  producer's tree when it goes idle (a type checker in watch mode), or
  after every change. Needs a copy (or copy-on-write) of the writer's
  tree, since the producer keeps writing into it.
- **Freeing snapshots**: retired `Output` trees are never freed (a
  consumer may still have files open in them); free one once no
  descriptor refers to it.
- **Cheaper change checks**: `Reads::changed` re-reads and re-hashes
  every file read; a file system could offer a cheap version (9P's qid
  version, a `Ram` write counter) to skip unchanged files.
- **A persistent cache**: reads are already content hashes; storing a
  run's reads with its published output (keyed by the harness and inputs)
  would let a later boot skip `npm ci` when nothing it read changed.
- **Interrupt-driven waiting**: the CPU spins while idle (no interrupts);
  a timer interrupt or WFI would let the host rest.

## Action cache

- **A portable identity**: the kernel image's hash misses after every
  rebuild and differs between machines (build paths); hashing what each
  action uses (binaries, embedded trees, argv, env, handler names) at
  build time would keep hits across harness edits and machines.
- **Cleanup**: nothing is ever removed (`xtask cache gc`, by age or size).
- **A remote cache** (S3, GCS): a host-side cache service in xtask, with
  the local directory in front; see the design notes from the cache
  discussion (no credentials, TLS or real time in the kernel).
- **Lazy trees**: a hit copies the whole tree into RAM; a file system
  reading blobs on demand would make big trees cheap.

## Downloads

- **xz archives**: only gzip is unpacked (Node ships both); an xz decoder
  would allow the smaller downloads.
- **Memory**: the archive stays in RAM while it's unpacked (and a cache
  hit reads each blob whole before copying a binary into place).
- **Failed outbound connections** show up as end of file, not
  `ECONNREFUSED`/`ETIMEDOUT`.
- **Smaller stack frames**: `miniz_oxide` builds its 43 KB state on the
  stack in debug builds (one reason the trap stack is 256 KiB).

## Networking

- **Host requests in tests**: `devserver-host` is checked by hand with
  `curl`; xtask could make requests to forwarded ports while a test runs.
- **Keep the listening socket across a restart**: a host connection that
  arrives while the server restarts is reset (nobody listens); the
  kernel could hold it until the new run listens.
- **Interrupts**: the network is only serviced while no thread can run
  (polling); a busy program delays packets.
- **Mapping ports**: `host_port!` forwards the same number; a different
  host port (`8080 => 80`) when two kernels run side by side.

## Not worth copying (decided)

- vDSO, real `AT_RANDOM`, ASLR: they cost reproducible output, and syscalls
  are cheap here.
- Wait queues with masks and the prepare/re-check/block loop (gVisor
  `waiter`, Starnix `task/waiter.rs`): they exist for real concurrency and
  lost wake-ups. Our `u64` keys plus `OnWake::Restart` are simpler.
- The `ERESTARTSYS` family and `restart_syscall`: only asynchronous signals
  interrupt a blocked syscall, and we deliver none.
- PI futexes, `FUTEX_WAKE_OP`, futex hash buckets; VMA trees; dentry trees,
  mounts, permissions; RCU fd tables: built for many processes and cores.
- Computing `AT_HWCAP` from ID registers: a fixed subset behaves the same
  emulated and with `--accel`.
