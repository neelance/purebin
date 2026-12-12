# Ideas for later

Improvements not made yet, many from comparing purebin with Fuchsia
Starnix and gVisor. They add code, so do each one when a program needs
it, not before. Today's behaviour is in the code's docs; an entry says
only what would change and why.

Reference paths are relative to the upstream repositories:
`fuchsia.googlesource.com/fuchsia` → `src/starnix/kernel/core/`, and
`github.com/google/gvisor` → `pkg/`.

## Reading user memory

- **Strings a page at a time** instead of checking every byte
  (`Ctx::user_cstr`; Starnix `mm/memory_accessor.rs`). Speed only.
- **A `Plain` trait instead of `Copy`** for `Ctx::read_user` and
  `UserPtr<T>::read`. With only `Copy`, reading a `bool` or an enum from
  arbitrary user bytes is undefined behavior. Starnix requires zerocopy's
  `FromBytes + IntoBytes + Immutable`; an `unsafe trait Plain` for
  integers, arrays and our `#[repr(C)]` structs would do. Size: S.
- **One primitive for kernel access to user memory** (`mmu::user_slice`),
  used by the trap path, `Ctx`, the thread-exit tid write and the stack
  writer, with user slices borrowed from `Ctx` instead of `'static`.
  Size: M.

## Memory

- **A write to a big file checks every page.** `Bytes::set_len` and a
  `Ram` file's copy-on-write ask whether anyone else holds any of its
  frames, so a file written in many small chunks is quadratic. The
  assertion needs only the pages written; copy-on-write could use a
  per-file count of outside holders.
- **A small region table instead of `LazyRegions`** (`mmu.rs`), which can
  only merge ranges: a fixed array of `(start, end, kind)` with a split
  helper and an `is_free(range)` query. It would allow honoring `mmap`
  address hints (gVisor `sentry/mm/vma.go` `findAvailableLocked`), an
  `munmap` whose addresses later mappings reuse and that fault until then,
  guard pages (next item), and range queries instead of the page loops in
  `mmap` (`MAP_FIXED` zeroing, `MAP_FIXED_NOREPLACE`, which today sees the
  whole reserved `brk` range as in use). Size: M.
- **Guard pages.** `PROT_NONE` ranges (thread stack guards, Go's
  reservations) that `mmu::fault_in` refuses, so a stack overflow gets a
  fault report instead of silently corrupting its neighbor; `mprotect`
  turns them back into memory. Needs the region table. Size: M.
- **`mremap` growth.** Ours maps a new region and copies, faulting in the
  old one's untouched pages and keeping both: growing a large array by
  `realloc` costs ~3× its final size (measured with Lua's tables). gVisor
  grows in place first and moves page mappings rather than data
  (`sentry/mm/syscalls.go`, `movePMAsLocked`).
  - S: extend the region if it is the last one allocated.
  - M: an `mmu::move_pages` relinking page-table entries, with a TLB
    invalidation per page.
- **Files in page-sized pieces.** `Ram` contents need physically
  contiguous runs (`mmu::alloc_contiguous`), which pages freed one by one
  don't provide.

## Threads and signals

- **Faults delivered as signals** (Go turns a nil dereference into a panic
  through `SIGSEGV`; OpenSSL probes CPU features by catching `SIGILL`,
  which would let the fetcher drop `OPENSSL_armcap`). `purebin_machine::signal`
  delivers what the kernel raises; this needs `trap.rs` to raise the fault
  to an installed handler before the fault report, a `siginfo` with
  `si_code` and `fault_addr`, and `sigaltstack`. Go installs handlers with
  `SA_SIGINFO|SA_ONSTACK|SA_RESTORER|SA_RESTART`, checks it runs on its
  signal stack, and decides nil-deref from `SEGV_MAPERR` and
  `fault_addr < 0x1000` (Go's `runtime/signal_unix.go`, `signal_arm64.go`;
  frame: gVisor `sentry/arch/signal_arm64.go`). Size: M.
- **A fault ends only its program** (exit 128 + signal), like
  `exit_group`, instead of the whole kernel.
- **`EFD_SEMAPHORE`**: a read returns 1 and decrements by 1 (gVisor
  `sentry/fsimpl/eventfd/eventfd.go`). Size: S.
- **`EPOLLET` per descriptor**: a readiness counter per open file instead
  of one global one would report exactly as Linux (gVisor
  `sentry/vfs/epoll.go`). Size: S.
- **A restarted syscall counted once** in the summary.
- **Pipes in pages**, as Linux: a non-blocking write there may get
  `EAGAIN` where ours writes a few bytes.

## Files

- **One-component lookups**: `lookup(dir, name)` with entries stored as
  {parent, name} would make renaming a directory easy and lookups
  linear in the depth (each lookup walks from the root). Size: M-L.
- **A directory's names hashed from what the program read** (`Reads`),
  rather than by listing it again, which misses a change in between.
- **`/proc/self/maps`, `/proc/meminfo`**: Node looks for them and works
  without; a `Generated` file could provide them.

## Processes

- **Cached exec answers.** For a program that execs pure children (a
  compiler under a build tool, npm install scripts). Sketch:
  - The exec handler answers `e.cached(t)` instead of `e.run(t)`. On a
    hit the child doesn't run: its stored effects are applied and it
    exits with the stored status (its parent's `wait4` and a `vfork`
    parent work as for a child that ran). On a miss it runs and is
    recorded.
  - The action is the exec'd process and everything it starts (gcc's
    cc1, as, ld); the outermost cached exec is the action.
  - Key: the program (name, hash of its binary), argv, environment and
    working directory. Whether to include the kernel image (or the
    program's syscall table) is open: it guards against a harness giving
    the same binary different behavior, but any harness change would
    miss every exec.
  - Record (several per key): the reads (`files.inputs()`, minus paths
    written before being read), the writes per tracked file system
    (created, changed, removed paths with contents), the bytes written to
    inherited descriptors (a pipe's reader gets them on a hit), and the
    exit status.
  - Uncacheable (run, not stored, logged with the reason): reading an
    inherited descriptor that isn't `/dev/null` or at end of file;
    answers from outside (host sockets, an untracked host directory:
    handlers would mark themselves); writing a
    file system that isn't tracked.
  - The harness says `cached` because whether a step is pure is its
    knowledge, as its permissions are; the checks catch a program that
    isn't, they don't make one that is.
  - First version: writes captured at the `Files` layer and read back
    when the action ends; `MAP_SHARED` writes unseen.
  - Test: a C parent runs a C "compiler" child three times (run, hit,
    miss after an input change), a fourth with stdin from a pipe
    (uncacheable).
  - Open: should `purebin_map` runs share these records?
- **Emulated programs**: the exec handler answers with kernel code (a
  `true`, an `uname -m`) instead of a process.
- **A refused exec as a STOP** (like an unimplemented syscall), so missing
  handler cases show while developing a harness.
- **Processes owning their subsystem instances**, so the image pool
  (`program.rs`: `Image`, its pool, `Subsystem::attached`/`released`,
  `subsystem::setting_up`) goes. Two changes, both needed:
  - Handlers take their instance from `Ctx` instead of capturing it
    (`fds.read()`). The syscall table is then per program and the
    16-byte trampoline goes. Sharing between processes (two bound to one
    `Fds`) needs another way to be said; every harness's table changes.
  - Instances are owned by their process and dropped with it, instead
    of `&'static` (`register_subsystem`). Only this ends the pool, which
    exists because a run-time process's setup leaked what it made.
  - Rules out: a reused image carrying a previous process's state (its
    working directory once). Do it if that recurs, or when something
    else needs instances that can be freed; until then a test that runs
    a reused image as a fresh one (as `run-limit` does for the working
    directory) is the cheaper guard. Size: L.

## Outputs and runs

- **A failure output**: a second output of a run, ready whatever its
  status, so a consumer can show why it failed (a test runner's report, a
  compiler's partial output).
- **Outputs published while running**: a server's execution could publish
  when it goes idle (a type checker in watch mode), or after every change.
  Needs a copy (or copy-on-write) of the writer's tree.
- **The cache's in-memory records freed**: every record read or stored
  stays for the boot.
- **Resting while idle**: `wfi` with the timer armed for the next deadline
  instead of spinning (a network kernel would still wake every
  millisecond to poll).
- **The abort backoff in the scheduler**, for every node kind, instead of
  `Run`'s own (`RETRY_*`) and the fetchers'.
- **Durability** (Salsa's): skip verifying groups of inputs that rarely
  change (the store, embedded files) when only others moved.

## Maps

- **A map knows only what it merges.** Today a mapping asks for runs
  with `g.run(tool, args, inputs)`, and `purebin_map::Graph` keeps every
  run asked for: the map's readiness and failures are those runs', its
  inputs as a node are those runs, and `Map::evaluate` counts users
  (`Run::used`, `Run::unused`) to drop the results of runs a new
  evaluation no longer asks for. Instead:
  - Mappings call `tool.run(..)` and `g.merge(run)`; `Graph::run` and
    the map's list of runs go. Merging *is* reading: the map reads the
    outputs it merges, as a run reads its inputs, so a run nobody reads
    (not merged, not an input of a merged run) isn't run, as everywhere
    in the graph.
  - The map's runs are the merged ones and what they reach through their
    inputs (`purebin_graph::walk`); its readiness, failure report and
    inputs come from those. Every program using `g.run` today
    (bench-map, codegen, lazy, map-mounts, map-chain, map-reuse) only
    asks for runs it merges or that a merged run reads, except
    map-reuse, whose `on_slow` would be merged before `on_quick` (the
    later merge wins, so `y.txt` still comes from `on_quick`).
- **Dropping results of what nothing needs, at the graph level**, not in
  maps: the evaluator already walks what its goals need before each
  step; a node that leaves that list gets a new `Node` hook (say
  `unneeded()`, empty by default), where a run lets go of its result
  (what `Run::unused` does at zero users). With the harness's steps in a
  task, the needed list is exactly what the goals wait for, the union of
  every step begun, so a result is dropped only when no goal needs it
  (a map re-evaluated after an edit no longer reading a deleted file's
  run), never because a step ended. Disposing of a whole graph would be
  an explicit action of its own, not needed yet.
- Size of both: about +120 −150 (purebin-graph's hook and its call,
  `Run` dropping its result there instead of counting users,
  purebin-map without `Graph::run`, the six programs, docs).

## The harness's future drives the graph

- **The kernel polls setup's future, and it drives the evaluator.**
  Today the evaluator is a subsystem stepped whenever the kernel is
  idle, and a harness's steps are a `purebin_run::task`, a node the
  evaluator polls: control runs kernel → evaluator → the harness's code.
  Turned around, it runs kernel → the future setup returns (and each
  `k.serve` future) → evaluator:
  - `wait(x)` drives evaluation: polled, it makes `x` a goal for this
    poll, takes an evaluator step, and is ready once `x`'s code is known.
    The goals are then exactly what the polled futures wait for now (what
    the `unneeded()` idea above needs). A wait still answers only on a
    later poll than the one that asked, so it never sees a status from
    before an edit made just before it.
  - The waker is real: a poll whose step moved wakes its future, and the
    kernel polls again soon (as a subsystem's `idle` returning true does
    today); with nothing moved, the kernel decides as now (exit,
    deadlock, stop behind a failure).
  - `Task` and `task()` go, with the waker check that finds the polling
    task and the `Known` adapter: setup returns `async move { .. }`, a
    step a helper builds is a future the block awaits, and nested steps
    are nested futures (many-nodes: 300 async blocks, no nodes).
- Open questions:
  - Library goals (`graph::goal` in the downloads, git, the mirror) stay
    ready "for whoever asks"; driven only by waits, a node no wait
    reaches never moves. Probably each is reached through a run something
    waits for, so those goals could go; check each.
  - Several futures (the exit code, servers) wait for different nodes,
    and the evaluator walks all its goals at once: each poll registers
    its future's waits and steps with everyone's. One evaluator shared,
    not a graph per future.
  - The kernel's one decision point still asks the evaluator whether a
    node waits for the outside (`keeps_alive`) and what failed (exit
    105): keep it registered for those, stepped only from `wait`.
- Size: about +200 −350 (the machine's waker and its polling in the
  idle loop, `purebin_run` without `Task`, about 40 harnesses without
  the `task(..)` wrapper, docs).

## Action cache

- **Skipping unchanged directories when checking reads**: remembering the
  hashes of the directories a run read would let a check skip one whose
  hash is the same; the key stays the reads. Worth it for a big tree that
  changed elsewhere. Keying an action by a tree's hash instead was
  dropped: any change anywhere misses, and store paths' names already key
  precisely.
- **A portable identity**: the kernel image's hash misses after every
  rebuild and differs between machines. Hashing what each action uses
  (binaries, embedded trees, argv, env, handler names) at build time would
  keep hits across harness edits and machines.
- **A cache shared between machines**: bazel-remote's S3 or GCS backend
  on the host, with the portable identity above.
- **Lazier trees**: a hit's whole manifest is read at once (afilio's
  `node_modules`: ~20 MiB). A manifest's chunks name their first paths, so
  a directory's lines could be read when it's opened, and the next packs
  read ahead while a program walks a tree. The harness's `Tree::read`
  can't wait, so a file of a lazily read result reads as missing there;
  a node that fetches a tree's files would let a phase wait for them.
- **More errnos in the summary**: its bitmask names errnos below 63 only.

## Node and npm

- **npm with install scripts** (`node-gyp`, shell scripts) needs spawn and
  exec in npm's tool (`purebin_posix::spawn`).
- **npm's updated lockfile as an output**: with `Lockfile::Unpinned`, npm
  writes no lockfile, since `/app` is read-only for it. Publishing it needs
  a writable per-run `/app`, read tracking that ignores what the run wrote
  itself, and the lockfile as an output of one file.
- **The npm mirror**: checking what it caches, fetching a cold install in
  one round rather than as npm asks, and a RAM cache (a rerun without
  npm's cache costs ~80 ms per package more).

## Nix

- **A closure's narinfos in one run**, rather than a fetcher run per level
  of references.
- **xz-compressed NARs** (older store paths), and binary caches other
  than cache.nixos.org (their keys in the harness).
- **A store path ready without its NAR**: a boot that runs a program from
  the store decompresses, checks and unpacks the whole NAR (Go, 234 MB:
  ~0.3 s). Keeping the unpacked store path in the cache as a tree (a
  manifest and a blob per file) would let a boot map its files instead.

## Networking

- **Failed outbound connections** show up as end of file, not
  `ECONNREFUSED`/`ETIMEDOUT`.
- **An outbound connection's local port** ignores a port bound before.
- **Host requests in tests**: `devserver-host` is checked by hand with
  `curl`; xtask could make requests to forwarded ports while a test runs.
- **Keep the listening socket across a restart**: a host connection that
  arrives while the server restarts is reset; the kernel could hold it
  until the new run listens.
- **Mapping ports** (`8080 => 80`), if a program needs a number other than
  its own.

## Host directories

- **Changes at exit**: a change FSEvents reports late (10 ms) misses a
  program that exits right after it. A barrier would close it: at exit
  the kernel asks xtask for a root with every event until then (a channel
  from the kernel to xtask, e.g. virtio-serial). `notify` has no flush:
  xtask could touch a file of its own and answer once its event came
  (FSEvents delivers in order), or call `FSEventStreamFlushSync`.
- **No scan at boot**: each boot stats every file (afilio: 141k files,
  ~0.8 s). xtask could keep the last tree and its FSEvents event ID and
  ask for the changes since (`since_when`, which `notify` doesn't expose).
- **Listings collected**: `target/purebin-cache/host-trees` keeps every
  listing ever written.

## Not worth copying (decided)

- ASLR: the same addresses every run keep crash reports and traces
  comparable.
- Wait queues with masks and the prepare/re-check/block loop (gVisor
  `waiter`, Starnix `task/waiter.rs`): they exist for real concurrency and
  lost wake-ups. Our `u64` keys plus `OnWake::Restart` are simpler.
- The `ERESTARTSYS` family and `restart_syscall`: a signal ends a wait as
  a wake, and the syscall restarts or returns `EINTR` by its kind.
- PI futexes, `FUTEX_WAKE_OP`, futex hash buckets; VMA trees; dentry trees,
  mounts, permissions; RCU fd tables: built for many processes and cores.
- The heap in what the machine always runs (dropping "nothing it always
  runs allocates", which `hello-asm` checks). It would remove only
  `alloc_frames`, `leak_in_frames`, the `ManuallyDrop` around `Owned`,
  and `IDLE_HOOKS` and `MAX_MODULES` as fixed arrays (~30-50 lines).
  `Table`, `MAX_SPACES` and `MAX_LAZY` stay, for reads without a lock;
  in-place `init`s stay, for structs too big for the kernel stack. The
  rule keeps the smallest kernels without a heap, and keeps the trap
  path and code holding `mmu::MEM` (taken after the heap's lock) from
  allocating.
