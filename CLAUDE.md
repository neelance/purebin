# purebin

Tiny per-program kernels (Rust, AArch64, QEMU `virt`) that each run one Linux
binary (static, or dynamically linked with its libraries as files). The
goal and the principles: the `purebin-machine` crate's docs
(`crates/purebin-machine/src/lib.rs`). `docs/CONVENTIONS.md`: how the Rust is written (imports, lints,
rustfmt: `cargo +nightly fmt --all`). `docs/IDEAS.md` holds improvements
deferred until a program needs them. History is the git log: each
commit message says what changed and why, with its code size (lines)
against the estimate.
To write a kernel for a program, read `README.md` first.

## Layout

- `crates/` — the `no_std` library, one crate per layer (each depends
  only on the ones above it; a kernel depends on what it uses):
  - `purebin-graph` (no dependencies; purebin-run evaluates it, and crates
    and harnesses with nodes name it directly): the graph a kernel
    evaluates and its scheduler's step: `Node`, `Step`, `ExitCode` (and
    `FirstFailure`), `walk` (the nodes the goals need, inputs
    first, into a `List`, indexed by address), `step`, `failures`,
    `Evaluator` (the goals, the list of what they need, reused, whether
    the last step waits outside). Tested on the host (`cargo test -p
    purebin-graph`; `xtask test` runs it). The machine doesn't know it:
    purebin-run's `graph` module glues it on (the evaluator a subsystem).
  - `purebin-machine` (the machine processes run on; its crate docs
    hold the project's goal and principles; harnesses and library crates
    depend on it by name; library crates' macros expand to
    `::purebin_machine::record!`, so their callers do too): boot, mmu (page tables), trap (vectors, fault
    reports), syscall (dispatch, handler registration, `syscalls!`, stop
    reports, trace, exit summary), args (typed arguments, `handler!`),
    heap (kernel `alloc`), kernel (`Kernel`: what `setup` configures, its
    tables from the page allocator), program (`Program`: binary, name,
    environment, summary counters, the pool of images its processes let
    go of), process (`Process`: a process of a program (it runs once),
    with its image (syscall table and subsystem instances; nothing set up
    is freed, so what a process made at run time lets go of is reused:
    its image by the next process of its program, its instances taking it
    on (`Subsystem::attached`), its slot by the next process, with a new
    pid); spawn, fork, `execve`; the current process; `process::load`: ELF
    loader, dynamic loader, initial stack with `AT_HWCAP`/`AT_HWCAP2` from
    the CPU's ID registers (`arch::hwcaps`), code modules for reports),
    subsystem (the `Subsystem` hooks, registration, polling devices),
    goals (jobs begun at boot, the idle loop: subsystems act,
    else the exit code is asked for), exit_code (`Job`: a process,
    or a graph through `purebin_run::evaluate`; `phases`), thread
    (threads on the one CPU: switching, block/wake, deadlock report),
    signal (a process's handlers, run for what the kernel raises: a
    child's end, `SIGCHLD`; the frame and `rt_sigreturn`),
    clock, bytes (`Bytes`: file contents, embedded or counted page
    frames, freed with their last holder; a page mapped from them holds
    it: `mmu::hold_frame`), ready (the ready-made handler list as strings:
    `ready_list.rs`), nr (syscall numbers), hash (SHA-256: the CPU's
    instructions, else the `sha2` crate), simd (`simd::with`: kernel code
    using FP/SIMD registers), virtio (glue for the `virtio-drivers` crate:
    DMA, finding devices), console/uart.
  - `purebin-posix`: plain
    handlers and subsystems with bound handlers, and sets of them that
    reach nothing beyond the process (`process::startup`, `mem::heap` or
    `fd::heap` (files mapped too), `fd::io`; `fs::glibc` for a
    dynamically linked glibc program, its loader and start: a harness's table then lists only what says something
    about the program): `fd` descriptors (`Open`:
    flags, offset, blocking), `pipe` (and `Chan`, the byte channel
    sockets use too), `fs` mounts and paths (one `Files` for a program and the
    processes it starts; a program's root and mounts are trees
    (`Tree::empty().file(..)`) or variables; `fs/overlay.rs`: the layer
    a program writes in, over its root and mounts (whiteouts, copy-up,
    mount points' directories), empty at each run's start
    (`files.ram_limit`;
    `files.mount_read_only` where writes fail, a Nix store always);
    `fs/ram.rs`: the layer's writable files in RAM (`Ram`, doc-hidden:
    the only file system anything is written in);
    `fs/tree.rs`: `Tree`,
    an immutable tree (a directory, a file, a link or nothing: `Tree::at`
    the tree at a path, mountable whatever its kind; `identity()`:
    `sha256:<hash>`, a named tree's `name:<name>`, an overlay's
    `overlay:<hash>` of its two trees' identities, its `at` walking only
    the upper tree; shared updates, a Merkle hash; a file may be
    here by hash and size only, its bytes fetched when a program opens
    it: `Fetch`, `FileSystem::fetch`; a directory by its hash only, listed
    on the first look inside: `Listing`, `Tree::listed`, a host directory's);
    `fs/var.rs`: `Var`, a variable holding trees (a `Source`, a run's output,
    a map's result, a checkout; a `Tree` mounted is one that always
    holds it, `tree.var()`): every input is one, of which `Files::mount`
    gives each run the tree it holds when the run starts (a file system
    mounted, `/dev`, `/proc`, isn't an input: nothing can be created in
    it, its files are devices or made at each open; programs write only
    in their layer); `fs/source.rs`: `Source`, a tree
    the harness edits; `fs/reads.rs`: read tracking,
    of the inputs: the root and every mount under the layer, each path
    of a named tree (`Tree::named`) by its identity there
    (`tree.at(path).identity()`: the name and the path, known before its
    contents are here, a store path's), else by what is there; `files.inputs()`, the
    root's first);
    trees come only from runs (`purebin_run`: a tool's run's output, what it wrote
    by exit 0, but `/tmp`; no deletions: what it deleted of its inputs is
    reported); `fs::overlay(lower, upper)`: a variable, one's tree over
    the other's (`Tree::overlay`, the upper's winning; a chain of
    commands on one tree); `fs::last_ready(var)`: the last value a
    variable had while ready;
    `fs/dev.rs`: `/dev/null` and `/dev/zero`; `fs/generated.rs`: files
    made by the kernel at each open, like `/proc`), `poll` eventfd/epoll,
    `spawn` (`Processes`: posix_spawn/vfork children, fork (memory copied
    at once), `execve` decided by the program's exec handler, `wait4`, `waitid`; a
    child's files are its parent's, every setup gets `(p, fds, files)`;
    the first process: `procs.process(p, root, setup)`, or a tool's:
    `procs.adopt(tool.program(), ..)`, `procs.started(p, fds, files)`
    in its setup),
    `console` for fd 1/2 without a table, mem, process, thread, time,
    signal, random (`host_entropy!`).
  - `purebin-run`: the build engine on the graph, above posix: `graph`
    (the graph's evaluator as a subsystem: `goal`,
    `purebin_run::evaluate(code)` a `Job`, `first_failure`; the
    types are `purebin_graph`'s, named there), and
    tools and runs (`Tool` and `Run`: a tool with arguments and inputs (variables,
    other runs: their results, or `fs::last_ready(var)`, the last value
    a variable had while ready; a host directory's trees), a node and a variable holding its
    last good output, decided by the engine the harness picked once (plain:
    always executed; the action cache: `cache.use_for_runs()`; its records
    keyed by the kernel image, or by a tool's label, `tool.identity`); a result
    stands while what it read holds (a store path's reads by its identity
    alone: fetched only if the run must execute), and an execution is cancelled (the
    run executed again) once something it has read changed; an aborted
    one is retried after a backoff; a server is a run whose execution
    doesn't end (`k.serve(purebin_run::evaluate(run))`, `Run::execution_ready`); a tool
    runs the binary at a path in its view (`Tool::new(k, path, ..)`: in
    an input, or in its own files, the same for every run,
    `tool.files(at, tree)`: an embedded binary,
    `Tree::empty().file(..)` at `/bin`; reports name it by the
    path's last segment, the action cache tells tools apart by their
    position in the kernel, or by their label); a tool may
    have a root (`tool.root(base)`) when no input is at `/`; an
    execution writes in its layer, empty at its start; its output is
    what it wrote, but under `/tmp` (its scratch space;
    `tool.stdout_to(path)`: its stdout a file of it),
    `run.output().at(dir)` a directory of it;
    `world()`: the world's state, one value per kernel (kernel
    argument `world=`, else the boot time), an input of runs that depend on
    more than their files (a branch's resolution); pooled
    executions, each giving its run its result at exit; `execution`:
    `Execution`, one execution of a run, its state (exited with a status,
    or aborted: `Process::abort`, the kernel couldn't give it an input),
    terminal output and cause).
  - `purebin-net`: TCP sockets between programs (a `Net` namespace,
    `Sockets` per program; `socketpair`, a connected pair in no `Net`; `host.rs`: ports reachable from the host,
    virtio-net + smoltcp, `host_port!`, `outbound!`).
  - `purebin-cache`: an action cache on the host, the engine of runs a
    harness picks (`purebin_cache::open(k, net, host_cache!())`,
    `cache.use_for_runs()`): results reused when reads match (a record
    holds its output's hash; a large output's contents are stored when an
    execution first uses it, `Var::used`, and read when a run needs
    them, `Tree::stored`, the run waiting; a variable cached as one,
    `fs::cache_as_one(var)`, is read as its identity, known without its
    contents from the output's hash and the path by a `(hash, path)`
    record, `Engine::keep_at`, `Load::hash_at`: an all-hits boot reads
    no contents for it, `programs/as-one-hit`; a result
    holding a blob the host lost is a miss: a program opening a file whose
    bytes can't be had aborts, its producer, `Var::lost`, executing
    again, then the program's run; EIO when nothing can make it again;
    `programs/lost-blob`), an
    execution with the same key in flight waited for, records kept in
    memory; reads and writes queued, done when devices are polled in
    rounds of gRPC calls (`cycle.rs`), a lookup (`Lookup`) computed again
    until it has what it asked for; a hit's tree read by its manifest, a
    pack when a file in it is opened, and stored again (a later run's
output holding it) by where its files are (`Fetch::stored_at`), not
their bytes; `remote` (the kernel's end of the
    proxy to the remote cache, `bin/cache-proxy` from `user/`: Rust std,
    tokio and h2, carrying the kernel's gRPC calls, large reads
    zstd-compressed and decompressed there; batches and answers through
    files the kernel makes). The fetchers (`purebin-fetch`, `purebin-git`)
    cache through it.
  - `purebin-host`: `p9` (the 9P2000.L client), `Host` (a host directory,
    `host_dir!` (only the files a command lists: `host_dir!(path, list =
    [..], path_prefix = "..", relist = [..])`; `host_dir!(path, git_files)`:
    only what `git ls-files` lists, not `.git`), as a variable holding its trees: xtask hashes it into
    listings and a root hash, written again when FSEvents says something
    changed; the kernel reads the root at most every 100 ms and when a
    program exits, lists directories on the first look, reads files over
    9P when opened, checked against their hashes).
  - `purebin-dashboard`: the dashboard program (`bin/dashboard`, Rust
    std, built from `user/` by xtask; its page `dashboard.html`): runs,
    each one's last execution (`Run::last_execution`), links, read from
    `/state/state.json` (a `purebin_posix::fs::Generated`
    file made at each open). Its `user/` crate's library (`http`) is the
    small HTTP server of the dashboard's programs.
  - `purebin-dashboard-files`: the file tree program the dashboard links
    to (`bin/files`, built the same way; its page `files.html`): shown
    trees mounted read-only under its `/srv`.
  - `purebin-fetch`: `download` (`Downloads`: files pinned by hash,
    fetched by one restricted curl program in parallel runs, checked by
    the kernel, cached),
    `nix` (store paths and their closures from cache.nixos.org: narinfo
    signatures checked, `.nar.zst` pinned by the narinfo's hash, unpacked
    into a `Tree` per store path, ELF files page-aligned; a closure's
    store, `closure.store()`/`nix.store_of`, is a variable holding its
    store paths' trees), `mirror` (an HTTPS
    server's immutable files over plain HTTP in a `Net`, served by the
    kernel, fetched by the downloads and cached by URL).
  - `purebin-node` (Node and its npm from the Nix store, pinned per
    version: `Node::v22`, `v24`, `v26`; run as a tool's runs: `node.store()`
    an input at `/nix/store`;
    `node.node_tool(k, mounts, setup)`: Node as a tool (a `Tool`), the
    syscalls Node itself needs (nothing outside the kernel), the store
    one of its inputs;
    `node.npm_tool(k, snapshot, project, setup)`: npm as a tool, its
    table, root, flags and registry (a mirror of registry.npmjs.org's
    tarballs, `purebin_fetch::mirror`; with a snapshot label also the
    package metadata, frozen under it), `npm.install(args, project)`
    (`npm ci`, or with a snapshot `npm install --no-save`),
    `npm.run(args, project)`), `purebin-git` (a repository's tree at
    a commit (`git.checkout`), or a branch or tag resolved as of the
    world (`git.resolve(url, name, world)`); shallow-cloned by git from the
    Nix store, run as processes with only its HTTPS helper on the
    network; cached by commit; `syscalls`: git's and the helper's
    tables), `purebin-map` (a tool run per item of an
    input tree, the outputs merged: a `Graph` of runs
    (`purebin_run`) per item whose inputs are variables or other runs'
    outputs, the merged ones' outputs in the result),
    `purebin-timeline` (a test in phases, on the public graph only:
    `Timeline`, versions of a tree declared up front, moved on (`next`)
    by a `steps` node observing what depends on them).
  - `purebin-all`: depends on every crate (for `cargo doc`; it
    re-exports nothing); checks that
    every entry of `ready_list.rs` names a real handler (`xtask test`
    builds it).
- `programs/<name>/` — one crate per program (scaffold with `xtask new`):
  `src/main.rs` (the **harness**: the kernel's definition, its `setup`), `bin/` (the Linux binary: not
  in the repository, built from `user/` by xtask (a Rust project or C files by itself, else `user/build.sh`) when the source
  changed; a link there to another program's binary is committed), `expected.txt`, optional
  `expected_exit`, `NOTES.md` (shortcuts taken), `user/` (the binary's source, a build script if xtask can't build it),
  optional `files/` (data files embedded with `root.file`), optional
  `expected_files/` (files the program must have written, checked via `files.export`),
  optional `expected_absent` (symbol prefixes the kernel must not link, e.g.
  `programs/hello-asm`: unused subsystems must be dropped by the linker).
- `xtask/` — host tool.

## Commands

Tools (Homebrew): rustup, qemu, zig (builds C test programs; xtask builds
every program's binary from source before kernels), podman (for its
gvproxy: kernels that connect out or use the action cache), bazel-remote
(the action cache), and Xcode's clang (`hello-asm`). Rust targets
(from rust-toolchain.toml): aarch64-unknown-none-softfloat (kernels),
aarch64-unknown-linux-musl (Rust test programs). rustup is keg-only: prefix with `export PATH=/opt/homebrew/opt/rustup/bin:$PATH` if `cargo` is missing.

- `cargo xtask new <program> <source.c>` — scaffold a program kernel (its `user/`, built)
- `cargo xtask run <program>` — build and boot in QEMU (exit code = kernel's exit code);
  `<program>` may be a path to a kernel's crate elsewhere (a workspace of
  its own, purebin's crates by path: `cargo xtask run ../project/harness`)
- `cargo xtask trace <program> [--only=futex,clone]` — same, logging every syscall (or just those)
  (`run`, `trace` and `test` add `<function+off>` to `pc`/`lr` addresses in kernel reports)
- `cargo xtask test [program...]` — build, boot, compare stdout/exit code with expectations
  (runs `purebin-graph`'s host tests, builds every kernel, then boots up to 8 at once;
  results in name order). `cargo test -p purebin-graph -p xtask`: just the host's tests (the graph's rules, host directories' trees).
- run/trace/test use the Mac's hypervisor (HVF) where there is one (Apple
  Silicon), else they emulate the CPU. `--emulate` asks for emulation
  (instruction tracing, a second check), `--accel` insists on HVF (what
  each mode offers: xtask's module docs). The suite: ~7 s accelerated, ~35 s emulated
  (the longest test, `git-clone`, ~5 s, mostly the network to GitHub;
  `gostuff`, whose binary Go from the Nix store builds in the kernel, takes
  ~1 s once that build is cached, ~10 s accelerated and ~2 min emulated the
  first time on a machine).
- `--release` (run/trace/test): builds with the release profile (the
  default is debug, which the suite's timings above are for).
- `--fp-save-always` (run/trace/test): a diagnostic build that saves the programs'
  FP/SIMD registers on every trap (see Gotchas). `programs/bench*` have no expected.txt: benchmarks, not tests.

Program crates build only for `aarch64-unknown-none-softfloat`; plain `cargo build` at the
root builds just `xtask`.

## Channels

Records xtask reads (`.purebin_*` sections) are declared by macros
(`host_dir!`, `outbound!`, ...) through `purebin_machine::record!`: each record
gets an input section of its own and no `#[used]`, so it's in the kernel
exactly when the code declaring it is (`crates/purebin-machine/linker.ld` gathers
them). `purebin_machine::record` also fills their NUL-padded fields; xtask reads
every `.purebin_*` section once per kernel (`Records`).

- Program fd 1 and `println!` → UART → QEMU stdout (what tests compare).
- Program fd 2 and `klog!` → second UART → QEMU stderr (`crates/purebin-machine/src/console.rs`).
  (Through `purebin_posix::console::write`, or `purebin_posix::fd`'s `Stdout`/`Stderr` open files.)
  The kernel exits by writing an exit marker line there and powering off
  (PSCI); xtask turns the marker into its exit code. No semihosting, so the
  same kernel runs emulated and accelerated.
- Host directories (`host_dir!`): records in the kernel's `.purebin_host_dirs`
  section; xtask adds a read-only `virtio-9p-device` per directory, and
  hashes each as a Merkle tree (`xtask/src/host_tree.rs`; its hashes kept
  in `target/purebin-cache/host-hashes` by inode, size, mtime and ctime):
  every directory's listing a file named by its hash
  (`target/purebin-cache/host-trees`, shared as `pbtrees`), each root's
  hash a file named by the directory's tag (shared as `pbroots`), written
  again when FSEvents (the `notify` crate) reports a change. A directory
  with only some files has those the record's command prints, run on
  the host in the directory (xtask knows nothing of git: `git_files` is
  a command and patterns in `purebin-host`): asked again for the paths
  that change (each after the record's prefix), or for all when a changed
  path matches one of the record's patterns.
- Outbound destinations (`outbound!`, granted per program with
  `sockets.allow_outbound`): records in `.purebin_outbound`; only then
  (or for the action cache) does xtask give the VM a network out: gvproxy (gvisor-tap-vsock, as Podman
  runs it; installed with Podman), a network stack in a process on the
  Mac, its connections the Mac's own. The kernel resolves the names
  (gvproxy's DNS) and refuses any other destination.
- Real randomness (`host_entropy!`): xtask adds a `virtio-rng-device`.
- Kernel arguments (`kernel_arg!`): records in `.purebin_kernel_args`;
  `xtask run/trace <program> name=value` checks the names and gives the
  values to QEMU's fw_cfg (`opt/purebin/args`), which the kernel reads
  over MMIO (`kernel_args.rs`). Not part of the kernel's identity.
- The fetcher's store paths (`purebin_fetch::download`'s curl and CA bundle): records
  in `.purebin_nix_prefetch`; before boot xtask walks their closures on
  the host (the Mac's curl) and puts each narinfo and compressed NAR into
  the action cache under the names the kernel looks up (it checks
  them: xtask isn't trusted; kept in `target/purebin-cache/prefetch`
  too). The fetcher can't fetch itself.
- The action cache (`host_cache!`): a record in `.purebin_host_cache`;
  xtask starts bazel-remote on free ports of the Mac's 127.0.0.1 (once
  per xtask invocation, its data in `target/purebin-cache/bazel-remote`,
  `xtask/src/remote_cache.rs`), gives the VM gvproxy's network (the Mac's
  127.0.0.1 is `10.0.2.100` there) and the gRPC port in fw_cfg
  (`opt/purebin/remote-cache`); the kernel's proxy program connects to
  it. xtask gives the kernel the image's SHA-256 through fw_cfg
  (`opt/purebin/identity`), the identity runs' records are filed under. Under `xtask test`, the
  identity is the image's hash with a nonce: no record of an earlier boot
  is filed under it, so tests never depend on earlier runs, while what
  isn't filed under it is shared (blobs in `cas`, fetchers' records in
  `ac`, and the records of runs of a tool keyed by a label instead of
  the kernel image, `tool.identity(label)`): Node is downloaded once,
  and gostuff's build happens once, not per test. Records are two
  levels in `ac` (a key's shapes, what its executions read in which
  ways; a result under the values those reads found):
  `crates/purebin-cache/src/lib.rs`.
- Ports reachable from the Mac (`host_port!`): records in
  `.purebin_host_ports`. They need vmnet-helper (Homebrew tap
  `nirs/vmnet-helper`, macOS 26+, no root; xtask fails without it, with
  the install command). xtask starts it on a free
  `10.77.<n>.0/24` (host-only: the Mac at `.1`), adds a
  `virtio-net-device` with vmnet's MAC on it, and names the MAC and the
  kernel's address (`.2`) in fw_cfg (`opt/purebin/net`): each port is at
  `http://10.77.<n>.2:<port>/`, so kernels run side by side with the
  same ports. xtask also names the address `<program>.local` while it
  runs (`dns-sd -P`, multicast DNS; `<program>-2.local` for a second
  one; `xtask/src/local_name.rs`) and prints URLs with that name.
  `purebin-net` listens there and never connects out through
  it. xtask prints every URL. A kernel with such a port runs until
  stopped. gvproxy is added only for outbound destinations; nothing
  comes in through it.
- Exported files (`files.export`): the kernel announces their addresses on the
  second UART, then waits after the exit marker; xtask copies them out of
  guest RAM over a QMP socket (`pmemsave`) and quits QEMU.
- `purebin_machine::exit(code)` → QEMU exit code. Kernel panic 101, unimplemented
  syscall 102, deadlock 103, a run aborted 104
  (`Process::abort`: the kernel couldn't give it an input; a tool's run
  retries it after a backoff; an input whose producer makes it again
  isn't waited for: the run decides again), stopped behind a failure 105 (nothing can
  run and the exit code waits for an output whose producer failed: the
  failures are named, `Node::failed`), program crash 128 + signal.

## Principles

- **Code, not configuration.** Kernels are configured only by their Rust
  code (`setup`). Don't add config files or xtask options that change what a
  kernel does (inputs, arguments, handlers, memory); improve the library API
  instead. xtask options only choose how to run (`--emulate`, `trace --only`).
  See the `purebin-machine` crate's docs.
- **Computed or observed.** A run's result is computed from its inputs
  (reusable from the cache); a test's main output is observed under the
  test's conditions, its starting cache one of them (`xtask test`: only
  content-addressed data and labelled tools' records hold for it, so its
  runs execute). A result that depends on more than its
  files names that state as an input. See the `purebin-machine` crate's docs.

## Gotchas

- The kernel builds for the soft-float target so the compiler never
  touches FP/SIMD registers; that's why traps don't save them. Kernel
  code that uses them on purpose runs inside `simd::with` (saves the
  program's registers around it): today only SHA-256 with the CPU's
  instructions (`hash.rs`, in assembly: Rust can't enable vector features
  on this target). `cargo xtask test` scans every kernel for FP/SIMD
  instructions outside the allowed functions (`FP_ALLOWED` in xtask). A
  dependency that would pick a SIMD backend must be forced onto its
  software one in `.cargo/config.toml`. `--fp-save-always` (run, trace,
  test) builds kernels that save them on every trap instead: if a crash
  goes away with it, suspect a clobbered register. Thread switches
  save/restore them (`simd::save_program`/`load_program`).
- A process's or program's state (`Process::state()`,
  `Program::state()`, `ctx.process()`) is a guard
  that panics if taken twice at once (two `&mut` would be undefined
  behavior): keep it in a short scope, never across calls back into the
  kernel or a handler. Reports use `try_state()` and skip instead.
- Never make a `virtio-drivers` transport just to look at a device:
  dropping a transport resets the device (use `virtio::devices`, which
  reads the registers raw, and `Slot::transport` once).
- Devices are polled (`Subsystem::poll`) while no thread can run, and at
  most every millisecond after a syscall (`subsystem::poll_devices_if_due`: a
  program polling in a loop mustn't starve its own packets): there are no
  interrupts.
- When no thread can run, the subsystems act (`Subsystem::idle`, in
  registration order, the first that acts ends the round; rounds follow
  one another, the devices polled only once nothing acts, a thread can
  run, a deadline comes or 20 ms passed: the action cache's lookups go
  together); the graph's
  evaluator (`purebin_run::graph`, a subsystem) takes one step: it advances the
  first needed node of the graph that isn't ready while its inputs are
  (`purebin_graph::Node`: runs (a tool's), maps, checkouts and store
  paths; not processes); the kernel's exit code and its servers come
  from a `Job` (`k.exit_code(job)`, `k.serve(job)`, begun at boot):
  a process (started at boot: what it mounts must be ready then; a
  program that waits for the graph is a tool's run), or a graph,
  `purebin_run::evaluate(code)` (its node a goal; several runs' codes
  combined: `purebin_run::graph::first_failure`); jobs one after another, each
  begun once the last is known and reported: `exit_code::phases` (one
  phase: a report); the model: `purebin_graph`'s docs; the walk, the
  step and the goals are that crate's, the evaluator's subsystem
  purebin-run's, the idle loop the machine's; the fetchers (downloads, git)
  are goal nodes too, needing their runs when something waits for
  them; other subsystems' `idle()` act too (the Nix store unpacking
  what was fetched); when none does, the exit
  code being known, the kernel exits with it (whatever still serves or
  watches); and the CPU spins until the next deadline or poll. A test
  that advances in phases is a node too: `purebin_timeline::steps(source, n,
  next)` observes its source n times, `next` reporting and moving an
  input on (a `Timeline` of versions). A program runs once. A client of a
  server in the same `Net` is a run whose input is
  `net.serving(port, server)`: what's served, named by the server's
  identity (`Run::identity`; `purebin_net::Server`).
  The scheduler (`thread::pick`) is the one place that decides to go on,
  exit (no thread left: with its exit code, `k.exit_code`), report a
  deadlock, or, when the exit code waits behind a failure (an output whose
  producer failed is never ready), name the failures and exit with 105.
  It goes on while a thread waits for the host (`ctx.block_for_host`:
  e.g. a connection bridged to the host; epoll asks its descriptors,
  `OpenFile::readied_by_host`) or a subsystem expects work from outside
  (`keeps_alive()`: ports reachable from the host, a host directory, a
  tool's run retrying an aborted execution) or a node's last `advance` said so
  (`Step::WaitsOutside`: a download waiting for DNS, a store path or a
  checkout being fetched; `Moved` and `Waits` are the other answers; `MovedQuietly`, a run whose
  lookup goes on, and `Settled`, a run answered from the cache, don't
  end the step). A
  wait another thread must end uses plain `ctx.block`.
- Threads switch after a syscall handler returns or at the timer's
  interrupt (`thread::schedule_if_needed` swaps the trap frame): when the
  thread blocked, yielded or exited, or ran for `thread::SLICE_NS` (10 ms)
  while another is runnable. The timer (`irq.rs`: GICv3, xtask asks for
  it, and the virtual timer) is armed whenever a program runs (also
  with one thread: it polls devices during a long computation), and
  interrupts only programs: the kernel runs with interrupts
  masked, so its code is never preempted. Handlers never wait, they call
  `ctx.block(...)`.
  Open files don't block at all: they return `EAGAIN`, and the descriptor
  layer (`purebin_posix::fd::Open::or_wait`) blocks on `ready_key()` unless
  `O_NONBLOCK`; whatever changes a file's readiness wakes `ready_key()`.
- An address space per process (`mmu::new_space`/`switch_space`); the kernel
  runs in the trapping process's and reads user memory through user VAs,
  but always validate with `Ctx::user_bytes` etc. first.
- RAM is 8 GiB (`mmu::RAM_SIZE`, must match xtask's `-m 8G`). Pages of
  embedded binaries are shared read-only (software bit `SHARED` in the
  PTE) and copied on the first write (`mmu::copy_on_write`, called from
  the EL0 permission-fault path and from `Ctx::user_bytes_mut`): never
  write to user memory without going through those.
- The kernel has one stack (`trap::TRAP_STACK`, 256 KiB; the summary
  reports its peak): boot, setup, idle hooks and every trap run on it.
  It has an unmapped guard page below it (`mmu::init`): an overflow
  faults with "KERNEL STACK OVERFLOW" instead of overwriting statics. Don't
  build big structs on them (debug builds copy them several times);
  initialize in place instead (see `ProcessState::init`). Exceptions taken
  in the kernel run on a small emergency stack (they're always fatal).
- Every directory under `programs/` must be a crate (`programs/.cargo` is
  excluded); a stray folder there breaks all cargo commands.
- The ready-made handler list (`crates/purebin-machine/src/ready_list.rs`) holds
  strings only: a function pointer there would link that handler into
  every kernel. `crates/purebin-all` includes it to check the paths.
- Items one crate needs from another but harnesses shouldn't use are
  `#[doc(hidden)] pub` (e.g. `process::current_process`).
- `nr.rs` is generated from musl's and strace's syscall tables; don't hand-edit numbers.
