# Ideas for later

Improvements we decided not to make yet, mostly from comparing purebin with
Fuchsia Starnix and gVisor (2026-11-22). The bugs that comparison found are
fixed and tested in `programs/edgecases`. These ideas add code, so do each
one when a program needs it, not before.

Reference paths are relative to the upstream repositories:
`fuchsia.googlesource.com/fuchsia` → `src/starnix/kernel/core/`, and
`github.com/google/gvisor` → `pkg/`.

## Files and descriptors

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
  - an `munmap` that lets later mappings reuse the addresses (today it
    frees the pages' RAM but the range stays reserved, demand-zero), and
    makes them fault until then (Linux: `SIGSEGV`);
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
  make Go run 4 threads that take turns on our one core (in 10 ms
  slices). A test, not a speedup. Size: S.
- **`EFD_SEMAPHORE`**: a read returns 1 and decrements by 1 (gVisor
  `sentry/fsimpl/eventfd/eventfd.go`). UNSUPPORTED today. Size: S.
- **`EPOLLET` per descriptor**: an edge-triggered watch is reported
  again after any readiness change anywhere (one global counter), a few
  more reports than Linux. A counter per open file would be exact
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

- **npm with install scripts** (packages that run `node-gyp` or shell
  scripts) need spawn/exec in npm's kernel (`sys::spawn`).
- **npm's updated lockfile as an output**: with
  `Lockfile::Unpinned`, `npm install --no-save` installs what the
  lockfile doesn't pin but writes no lockfile (`/app` is read-only for
  npm). Publishing the lockfile npm would write needs a writable,
  per-run `/app` (and read tracking that ignores what the run wrote
  itself). The lockfile would be an output of one file (a tree with one
  file: outputs keep one kind of value). In `devserver-host` `/app` is
  a host directory, which can't be snapshotted cheaply over 9P.
  Proposal: no snapshot; if a tracked read changes during the run, the
  run is stale (not stored) and starts again, as actions already do
  when an input changes mid-run.
- **The npm mirror's open points**: the mirror doesn't check
  what it caches (npm does), and a cold install fetches in rounds as
  npm asks (the lockfile cache fetched everything in one curl run).
- **Writable file systems a cached action doesn't track**: `cache.action`
  could refuse a program whose writable mounts (other than its root,
  fresh at each run) are neither its output nor tracked (today the
  harness has to remember).
  Similarly, a mirror without an in-kernel RAM cache reads each blob
  over 9P per request: a rerun of npm (its cache gone) costs ~80 ms per
  package more than one with npm's cache kept.
- **More errnos in the summary**: its bitmask names errnos below 63 only
  (`EAFNOSUPPORT` shows as "other").
- **`/proc/self/maps`, `/proc/meminfo`**: Node looks for them and works
  without; a generated file system could provide them.
- **Demangling C++ names** in xtask's symbolizer (they're shown mangled).

## Several programs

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
- **Cheaper change checks for host directories**: other file systems
  have a version (`FileSystem::version`), a host directory has none and
  is re-read on every check; 9P's qid version could serve.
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

- **Contiguous memory**: `Ram` file contents need physically contiguous
  runs (`mmu::alloc_contiguous`, from the never-used part of RAM); pages
  freed one by one (`munmap`) don't help them. Files in page-sized pieces
  would use any free page.
- **The fetcher's UDP sockets**: curl's resolver (c-ares) opens three UDP
  sockets at startup, reported UNSUPPORTED; curl then uses the kernel's
  addresses (`resolve` lines), so nothing is lost.
- **Signals for OpenSSL's CPU probing**: the fetcher gets
  `OPENSSL_armcap` (the features `AT_HWCAP` promises) because OpenSSL
  would try instructions and catch `SIGILL`.
- **Mapped steps on several CPUs**: `purebin_map` runs its workers
  interleaved on the one CPU, so CPU-bound tools gain nothing from more
  workers; with several CPUs they would run truly at once. Also: the
  input is fingerprinted (all contents hashed) at every idle check, and
  copied into every published tree; a generation counter on `Ram` and a
  merged view instead of a copy would make both cheap.
- **Retrying downloads**: a file the fetcher didn't get is logged and
  given up for that request (npm then fails on its own); the next request
  for it tries again. A dev server could retry on its own once the
  network is back.
- **`FileSystem::contents` lends `&'static` bytes** that `Ram` frees on
  unlink or truncate: the npm cache made from a lockfile (since replaced
  by the mirror) hashed freed memory once.
  A borrow tied to the file system, or bytes kept alive by an `Rc`.

- **Failed outbound connections** show up as end of file, not
  `ECONNREFUSED`/`ETIMEDOUT`.

## Networking

- **Host requests in tests**: `devserver-host` is checked by hand with
  `curl`; xtask could make requests to forwarded ports while a test runs.
- **Keep the listening socket across a restart**: a host connection that
  arrives while the server restarts is reset (nobody listens); the
  kernel could hold it until the new run listens.
- **Interrupts**: the network is serviced while no thread can run, and at
  most every millisecond after a syscall; a program computing without
  syscalls delays packets.
- **Mapping ports**: a port is reachable at its own number on the
  kernel's address; a different number (`8080 => 80`) if a program
  needs one.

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

## Simpler structure (second comparison, 2026-11-23)

The second comparison with Starnix and gVisor asked what would make
purebin simpler. Done: the descriptor layer (`sys::fd::Open`: access
mode, offset, `O_APPEND`, `O_NONBLOCK` and blocking for every kind of
file; files return `EAGAIN`) and one byte channel for pipes and sockets
(`sys::pipe::Chan`). Left, each a simplification of its own:

- **`ReadOnly` as a frozen `Ram`**: `Ram` already serves embedded bytes in
  place; `ReadOnly` keeps a second node table, open-file type and listing
  (~250 lines). Size: M.
- **One-component lookups**: `lookup(dir, name)` with entries stored as
  {parent, name} would make renaming a directory easy and make `Host`'s
  9P walks linear in the depth (today each lookup walks from the root).
  Size: M-L.
- **`send_tree` on `sys::fs::walk`**: it walks a program's files through
  its mount table (mounts below the exported directory included), so it
  can't use the one-file-system `walk` that `put_tree`, `purebin-map` and
  git's `take_clone` share. A walk over `Files` would cover it. Size: S.
- **Memory**: one primitive for kernel access to user memory
  (`mmu::user_slice`) used by the trap path, `Ctx`, the thread-exit tid
  write and the stack writer; user slices borrowed from `Ctx` instead of
  `'static`. `LazyRegions` grown into a small mapping list would make a
  real `munmap` ~10 lines (see the region table above). Size: M.
- **Program lifecycle**: an `enum Run { Waiting, Running, Exited }`
  instead of `held`/`exited`/`aborted`. Size: S.

Reported and not fixed (small, or needing the structure above):
- `MAP_FIXED_NOREPLACE` sees the whole reserved `brk` range as in use
  (`EEXIST` where Linux would map); needs the region table.
- A blocking syscall that restarts is counted again in the summary.
- `Host::stat` of a file deleted on the host between lookup and stat
  gives a zeroed `Stat` instead of `ENOENT`.
- `Reads` hashes a directory's names by listing it again rather than
  from what the program read (a change in between goes unseen).
- An outbound connection's local port ignores a port bound before.
- Pipes take as much of a write as fits; Linux works in pages, so a
  non-blocking write may get `EAGAIN` there where we write a few bytes.

## Scheduling

- **Goal kinds.** `Once` (a plain program), `Watch` (what
  `rerun::when_changed` does: run again whenever what it read is out of
  date and current again) and `Serve` (the same for a program that
  doesn't end: restarted on a new version of what it read) would name
  what a harness wants, e.g. for the devserver:
  `server_files.mount("/app/node_modules", deps); k.goal(server).serve();`.
- **Host directories once for all readers.** A host directory has no
  version (no change notification over 9P), so each reader re-reads
  what it read; checking each path once per pass for all readers would
  cost less with many rules over one directory.
- **The abort backoff in the scheduler**: today each `Action` keeps its
  own (`RETRY_*`); a failed or aborted value could be retried by the
  scheduler for every node kind.
- **Durability** (Salsa's): skip verifying groups of inputs that rarely
  change (the store, embedded files) when only others moved.

## Processes

- **Cached exec answers.** Waits for a program that execs pure children
  (a compiler under a build tool, npm install scripts); git's children
  talk to the network or read their parent's pipes, and a clone is
  cached by commit in `purebin_git` already. Sketch:
  - The handler answers `e.cached(t)` instead of `e.run(t)`. On a hit
    the child doesn't run: its stored effects are applied and it exits
    with the stored status (its parent's `wait4` and a `vfork` parent
    work as for a child that ran). On a miss it runs and is recorded.
  - The action is the exec'd process and everything it starts (gcc's
    cc1, as, ld: one action); the outermost cached exec is the action.
  - Key: the template (name, hash of its binary), argv, environment and
    working directory. Unlike `cache::Key`, perhaps not the kernel
    image: any harness change would miss every exec, and the binary
    and argv say more about a compiler run. To decide: the image (or
    the template's syscall table) guards against a harness giving the
    same binary different behavior with the same reads.
  - Record (several per key): the reads (`files.inputs()`, minus paths
    written before being read); the writes per tracked file system (a
    diff: created, changed, removed paths with contents); the bytes
    written to inherited descriptors, per descriptor number (a pipe's
    reader gets them on a hit); the exit status (any status, as for
    actions; not aborted runs).
  - Uncacheable (run, not stored, logged with the reason): reading an
    inherited descriptor that isn't `/dev/null` or at end of file;
    answers from outside (host sockets, host clock, real randomness, an
    untracked host directory: handlers would mark themselves); writing
    a file system that isn't tracked.
  - The harness says `cached` because whether a step is pure is its
    knowledge, as its permissions are; the checks catch a template that
    isn't, they don't make one that is.
  - First version: records never removed; writes captured at the
    `Files` layer (`openat` for writing, `mkdirat`, `unlinkat`,
    `renameat`, `symlinkat`, `ftruncate`) and read back when the action
    ends; `MAP_SHARED` writes unseen.
  - Test: a C parent runs a C "compiler" child three times (run, hit,
    miss after an input change), a fourth with stdin from a pipe
    (uncacheable).
  - Open: should `purebin_map` runs share these records, so a map step
    and a cached exec of the same tool share hits?
- **Emulated programs**: the exec handler answers with kernel code (a
  `true`, an `uname -m`) instead of a process.
- **Copy-on-write `fork`**: today `fork` copies private pages at once.
  It would reuse the `SHARED` bit and `mmu::copy_on_write`, plus
  reference counts on frames. For a big process that forks workers.
- **A refused exec as a STOP?** Today it's a log line and an errno; a
  STOP (like an unimplemented syscall) would make missing handler cases
  visible while developing a harness.

## Nix

- **Fetch a closure's narinfos in one run**: references are found level
  by level today (a fetcher run per level).
- **xz-compressed NARs** (older store paths), and binary caches other
  than cache.nixos.org (their keys in the harness).
