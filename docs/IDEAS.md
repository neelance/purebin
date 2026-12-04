# Ideas for later

Improvements we decided not to make yet, many from comparing purebin with
Fuchsia Starnix and gVisor (2026-11-22). These ideas add code, so do each
one when a program needs it, not before.

Reference paths are relative to the upstream repositories:
`fuchsia.googlesource.com/fuchsia` → `src/starnix/kernel/core/`, and
`github.com/google/gvisor` → `pkg/`.

## Files and descriptors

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

- **A write to a big file checks every page.** `Bytes::set_len` asserts
  that nobody else holds the bytes (`is_shared`: every frame's holders),
  and a `Ram` file checks it too to decide copy-on-write: each write to
  a file costs its size in pages, so a file written in many small chunks
  is quadratic. Checking only the pages the write touches would do for
  the assertion; copy-on-write needs to know whether any page is held
  (a mapping, a tree), which a per-file count of outside holders could
  answer at once.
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
  both copies: a program growing a large array by `realloc` pays ~3×
  its final size (measured with Lua's tables).
  - S: if the region is the last one allocated, just extend it (with or
    without `MREMAP_MAYMOVE`).
  - M: an `mmu::move_pages` that relinks page-table entries, with a TLB
    invalidation per moved page (as `mmu`'s copy-on-write does).
- **Contiguous memory**: `Ram` file contents need physically contiguous
  runs (`mmu::alloc_contiguous`, from the never-used part of RAM); pages
  freed one by one (`munmap`) don't help them. Files in page-sized pieces
  would use any free page.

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
  It would also let the fetcher drop `OPENSSL_armcap` (OpenSSL probes
  CPU features by catching `SIGILL`). Size: M.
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
- **`ctx.block_until_ready(key, deadline)`**: a named shorthand for
  `OnWake::Restart`, now that restarts keep their deadline. It would be the
  one documented way to write a blocking read or poll. Size: S.

## Node and npm

- **npm with install scripts** (packages that run `node-gyp` or shell
  scripts) need spawn/exec in npm's kernel (`purebin_posix::spawn`).
- **npm's updated lockfile as an output**: with
  `Lockfile::Unpinned`, `npm install --no-save` installs what the
  lockfile doesn't pin but writes no lockfile (`/app` is read-only for
  npm). Publishing the lockfile npm would write needs a writable,
  per-run `/app` (and read tracking that ignores what the run wrote
  itself). The lockfile would be an output of one file (a tree with one
  file: outputs keep one kind of value). In `devserver-host` `/app` is
  a host directory's trees.
- **The npm mirror's open points**: the mirror doesn't check
  what it caches (npm does), and a cold install fetches in rounds as
  npm asks (the lockfile cache fetched everything in one curl run).
- **A RAM cache in the mirror**: without one, it reads each blob from
  the action cache per request: a rerun of npm (its cache gone) costs ~80 ms per package
  more than one with npm's cache kept.
- **More errnos in the summary**: its bitmask names errnos below 63 only
  (`EAFNOSUPPORT` shows as "other").
- **`/proc/self/maps`, `/proc/meminfo`**: Node looks for them and works
  without; a generated file system could provide them.

## Several programs

- **A fault in one program** ends the whole kernel today; it could end
  just that program (exit code 128 + signal), like `exit_group`.

## Outputs and re-runs

- **A failure output.** An output is ready only after a success; what a
  failed execution wrote (a test runner's report, a compiler's partial
  output) is dropped. A second output of a run, ready whatever the
  status, would let a consumer show why it failed. Not built: no harness
  needs it yet.
- **Outputs published while running**: a run's output is its layer at
  exit 0; a server's execution (one that doesn't end) could publish when
  it goes idle (a type checker in watch mode), or after every change (a
  rule on the tool). Needs a copy (or copy-on-write) of the writer's
  tree, since the producer keeps writing into it.
- **Leaks**: what's made at run time is freed (`programs/leaks`,
  `programs/leaks-outputs` check it; the mirror and the downloads, which
  need the network, by reading the code). What lives for the run by design:
  what setup makes (`Ram::new`, `Tree::mount`, subsystems, `Box::leak` in
  constructors), and a program's pooled images (as many as it had
  processes at once), and a map tool's runs (one small struct per
  distinct arguments and inputs ever asked for; a run no evaluation uses
  lets go of its output tree). Not freed yet: the cache's in-memory
  records (every record read or stored this boot).
- **Resting while idle**: with nothing to run, the CPU spins until the
  next deadline or poll; `wfi` with the timer armed for that deadline
  would let the host rest (devices are polled, so a network kernel
  would still wake every millisecond).

## Action cache

- **Skipping unchanged directories when checking reads**: a `Tree`'s
  hash (each directory's over its sorted entries) says whether anything
  under a directory changed. Remembering the hashes of the directories
  a run read would let checking its reads skip one whose hash is the
  same, instead of comparing its recorded reads one by one; the key
  stays the reads. Worth it for a big tree that changed elsewhere.
  (Keying an action by a tree's hash instead of its reads was
  considered and dropped: coarser, any change anywhere misses, and for
  store paths names already key as precisely.)
- **A portable identity**: the kernel image's hash misses after every
  rebuild and differs between machines (build paths); hashing what each
  action uses (binaries, embedded trees, argv, env, handler names) at
  build time would keep hits across harness edits and machines.
- **Cleanup**: nothing is ever removed (`xtask cache gc`, by age or size).
- **A remote cache** (S3, GCS): a host-side cache service in xtask, with
  the local directory in front; see the design notes from the cache
  discussion (no credentials, TLS or real time in the kernel).
- **Lazier trees**: a hit's files are read when opened, but its whole
  manifest at once (afilio's `node_modules`: ~20 MiB). A manifest's
  chunks name their first paths, so a directory's lines are a range of
  chunks, which could be read when it's opened. A program walking a
  tree waits once per pack; reading the next packs ahead would hide
  that. The harness's `Tree::read` can't wait: a result over 1 MiB is
  read lazily and its files read as missing there (a node that fetches
  a tree's files would let a phase wait for them).


## Networking

- **Failed outbound connections** (to destinations outside the kernel)
  show up as end of file, not `ECONNREFUSED`/`ETIMEDOUT`.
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

## Simpler structure (second comparison, 2026-11-23)

The second comparison with Starnix and gVisor asked what would make
purebin simpler. Done: the descriptor layer (`purebin_posix::fd::Open`: access
mode, offset, `O_APPEND`, `O_NONBLOCK` and blocking for every kind of
file; files return `EAGAIN`) and one byte channel for pipes and sockets
(`purebin_posix::pipe::Chan`). Left, each a simplification of its own:

- **One-component lookups**: `lookup(dir, name)` with entries stored as
  {parent, name} would make renaming a directory easy and make `Host`'s
  9P walks linear in the depth (today each lookup walks from the root).
  Size: M-L.
- **Memory**: one primitive for kernel access to user memory
  (`mmu::user_slice`) used by the trap path, `Ctx`, the thread-exit tid
  write and the stack writer; user slices borrowed from `Ctx` instead of
  `'static`. `LazyRegions` grown into a small mapping list would make a
  real `munmap` ~10 lines (see the region table above). Size: M.

Reported and not fixed (small, or needing the structure above):
- `MAP_FIXED_NOREPLACE` sees the whole reserved `brk` range as in use
  (`EEXIST` where Linux would map); needs the region table.
- A blocking syscall that restarts is counted again in the summary.
- `Reads` hashes a directory's names by listing it again rather than
  from what the program read (a change in between goes unseen).
- An outbound connection's local port ignores a port bound before.
- Pipes take as much of a write as fits; Linux works in pages, so a
  non-blocking write may get `EAGAIN` there where we write a few bytes.

## Scheduling

- **Host directories' changes at exit.** A change FSEvents reports late
  (10 ms) misses a program that exits right after it: its result stands
  until the new root is read. A barrier would close it: at exit the
  kernel asks xtask for a root that has every event until then, and the
  result waits for the answer (a channel from the kernel to xtask, e.g.
  virtio-serial). `notify` has no flush: xtask could touch a file of its
  own in the directory and answer once that file's event came (FSEvents
  delivers in order), or call `FSEventStreamFlushSync` through a
  binding of its own.
- **Checking reads against a new tree by subtrees.** `Reads::changed`
  looks up every path a run read in the new tree; a directory whose hash
  is the same in both trees holds for everything read under it (a host
  directory's change would cost its depth, not every path read).
- **Host directories without a scan at boot.** Each boot stats every
  file (afilio: 141k files, ~0.8 s, on the boot's critical path even
  begun during the build). FSEvents keeps a history: xtask could keep the
  last tree and its event ID, and ask for the changes since
  (`since_when`; `notify` doesn't expose it, a binding of our own would).
- **Host directories' listings collected.** `target/purebin-cache/host-trees`
  keeps every listing ever written.
- **The abort backoff in the scheduler**: today `Run` keeps its own
  (`RETRY_*`); a failed or aborted value could be retried by the
  scheduler for every node kind (the fetchers have their own).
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
  - Key: the program (name, hash of its binary), argv, environment and
    working directory. Unlike `cache::Key`, perhaps not the kernel
    image: any harness change would miss every exec, and the binary
    and argv say more about a compiler run. To decide: the image (or
    the program's syscall table) guards against a harness giving the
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
    knowledge, as its permissions are; the checks catch a program that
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
- **A store path ready without its NAR.** A boot that needs a store
  path reads the cached decompressed NAR, checks `NarHash` over all of it
  and unpacks it (Go, 234 MB: ~0.3 s accelerated). A run the cache
  answers no longer fetches it at all (its reads hold by identity), so
  this matters only where a program runs from the store. Keeping an
  unpacked store path in the cache as a tree (a manifest in `cas/`, a
  blob per file; checked per file as read, or once against its own hash
  recorded when it was first unpacked) would let a boot map files
  instead of decompressing.
- **Identities that must be resolved.** A run decides with a store
  path's identity, known at setup. A git checkout of a branch knows its
  commit only after `ls-remote`: as an input whose identity is a node of
  its own, a run over an unmoved branch could hit without cloning.
