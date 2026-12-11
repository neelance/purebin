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
  only on the ones above it; a kernel depends on what it uses). Each
  crate's docs hold its model; this list says where to start.
  - `purebin-graph` (no dependencies; tested on the host): the graph a
    kernel evaluates and its scheduler's step: `Node`, `Step`,
    `ExitCode`, `walk`, `step`, `Evaluator`.
  - `purebin-duty` (no dependencies; tested on the host): the idle
    duty's decisions from one snapshot: when the subsystems act (`Pace`),
    and whether the kernel goes on (`decide`).
  - `purebin-machine`: the machine processes run on; its crate docs hold
    the project's goal and principles. Start from `Kernel` (what `setup`
    configures), `cores` (the locks and their order), `domain` (a
    process started by kernel code and its descendants, with ids and a
    lock of their own: each execution's), `lock`, `Program`, `Process` (`process::load`: the ELF and
    dynamic loaders), `Subsystem`, `syscall` (dispatch, `syscalls!`, stop
    reports), `args` (`handler!`), `exit_code` (`Job`), `goals` (the idle
    loop), `thread`, `mmu`, `trap`, `signal`, `bytes`, and `record`
    (`record!`, behind every channel's macro). `user/`: the vDSO
    (`Process::no_vdso`), built into `bin/vdso.so`.
  - `purebin-posix`: the POSIX handlers and subsystems a harness
    registers (crate docs: instances, handler sets such as
    `process::startup` and `fs::glibc`). `fd` (`Fds`, `Open`, `OpenFile`),
    `pipe`, `poll` (eventfd/epoll), `mem`, `process`, `thread`, `time`,
    `signal`, `random` (`host_entropy!`), `console` (fd 1/2 without a
    table). `fs`: files by path and the model of inputs (module docs):
    `Files` (mounts, `inputs()`), `Tree` (`fs/tree.rs`: immutable,
    hashed, named, overlaid, fetched later), `Var` (`fs/var.rs`:
    `fs::overlay`, `last_ready`, `cache_as_one`), `Source`, the layer a
    program writes in (`fs/overlay.rs` over `fs/ram.rs`), read tracking
    (`fs/reads.rs`), `Dev` and `Generated` (`/dev`, `/proc`-like files).
    `spawn`: `Processes` (posix_spawn, vfork, fork, `execve` decided by
    the program's exec handler, `wait4`; `process`, `adopt`, `started`).
  - `purebin-run`: the build engine on the graph. `Tool` (a program, its
    setup and mount points: `Tool::new`, `root`, `files`, `identity`),
    `Run` (a tool with arguments and inputs, as a node: `run.output()`),
    `graph` (the evaluator as a subsystem: `evaluate`, `goal`,
    `first_failure`), `execution` (`Execution`), `world()`.
  - `purebin-net`: TCP sockets between programs: `Net` (a namespace),
    `Sockets` (one per program); `host_port!` and `outbound!` for
    connections with the host (`host.rs`: virtio-net and smoltcp).
  - `purebin-cache`: the action cache on the host, an engine of runs
    (`open`, `host_cache!`, `Cache::use_for_runs`; `host_cache!(gcs:
    "bucket")` puts a Google Cloud Storage bucket behind the Mac's
    cache). Its crate docs hold its entries, lookups and trees; `cycle.rs` the rounds of gRPC calls;
    `remote.rs` the kernel's end of `bin/cache-proxy` (built from
    `user/`). The fetchers cache through it.
  - `purebin-host`: host directories as inputs: `Host` and `host_dir!`
    (hashed and served by xtask, `xtask/src/host_tree.rs`, over a
    virtio console port: `link`).
  - `purebin-dashboard`: the dashboard, a program (`bin/dashboard`)
    showing each run's last execution (`purebin_dashboard::serve`).
    `purebin-dashboard-files`: the file tree it links to (`bin/files`;
    `serve`, `FileTree::show`).
  - `purebin-fetch`: files from the internet, pinned by hash: `download`
    (`Downloads`, a restricted curl), `nix` (store paths and their
    closures: `Nix::closure`, `Closure::store`), `mirror` (an HTTPS
    server's immutable files in a `Net`).
  - `purebin-node`: Node and npm from the Nix store as tools
    (`Node::v26`, `Node::node_tool`, `Node::npm_tool`, `Npm::install`).
    `purebin-git`: a repository's tree at a commit (`Git::checkout`,
    `Git::resolve`). `purebin-map`: a tool run per item of a tree, the
    outputs merged (`Map`). `purebin-timeline`: a test that moves an input
    through versions (`Timeline`, `steps`).
  - `purebin-all`: depends on every crate, for `cargo doc`, and checks
    that `ready_list.rs` names real handlers.
- `programs/<name>/` — one crate per program (scaffold with `xtask new`):
  `src/main.rs` (the **harness**: the kernel's definition, its `setup`),
  `user/` (the binary's source), built by xtask into `bin/` (not in the
  repository; a committed link there may point at another program's
  binary; `xtask/src/user_bins.rs`), `expected.txt`, optional
  `expected_exit`, `expected_files/` and `expected_absent` (what `test`
  checks: xtask's module docs), `NOTES.md` (shortcuts taken), optional
  `files/` (data files the harness embeds).
- `xtask/` — host tool: builds programs and kernels, boots them in QEMU,
  and gives each kernel what its records ask for (`xtask/src/main.rs`).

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
  (runs `purebin-graph`'s and `purebin-duty`'s host tests, builds every kernel, then boots up to 8 at once;
  results in name order). `cargo test -p purebin-graph -p purebin-duty -p xtask`: just the host's tests (the graph's rules, the idle duty's, host directories' trees).
- run/trace/test use the Mac's hypervisor (HVF) where there is one (Apple
  Silicon), else they emulate the CPU. `--emulate` asks for emulation
  (instruction tracing, a second check), `--accel` insists on HVF (what
  each mode offers: xtask's module docs). The suite: ~13 s accelerated, ~110 s emulated (18 cores)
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

- A kernel declares what it needs from the host with macros (`host_dir!`,
  `outbound!`, `host_port!`, `host_cache!`, `host_entropy!`,
  `kernel_arg!`) built on `purebin_machine::record!`. A record is in the
  kernel exactly when the code declaring it is linked, so xtask sets up
  only what a kernel can use. xtask's module docs list what each record
  gets.
- Program fd 1 goes to the first UART (QEMU's stdout, what tests
  compare). fd 2 and `klog!` go to the second (stderr). The kernel exits
  by writing an exit marker there and powering off
  (`purebin_machine::console`); xtask exits with the marker's code. There
  is no semihosting, so the same kernel runs emulated and accelerated.
- Exit codes: the kernel's own are listed on `purebin_machine::exit`
  (101 panic, 102 unimplemented syscall, 103 deadlock, 104 run aborted,
  105 stopped behind a failure). A program killed by a signal gives
  128 + signal.
- Under `xtask test` each boot's action-cache identity is its own, so
  tests never depend on earlier runs' records (`uses_cache` in xtask).
- Ports reachable from the Mac need vmnet-helper (Homebrew tap
  `nirs/vmnet-helper`, macOS 26+, no root). xtask prints each port's URL
  at `<program>.local`.
- Host directories are hashed by xtask into Merkle trees, watched with
  FSEvents (`xtask/src/host_tree.rs`), which serves listings and files
  by hash to the kernel and sends new roots (`purebin_host::Host`).
- Kernel arguments: `xtask run <program> name=value`, only for names the
  kernel declares (`purebin_machine::kernel_args`). They are not part of
  the kernel's identity.

## Principles

The `purebin-machine` crate's docs state them; the two that most often
decide a change:

- **Code, not configuration.** Kernels are configured only by their Rust
  code (`setup`). xtask options only choose how to run (`--emulate`,
  `trace --only`); improve the library API instead of adding options or
  config files.
- **Computed or observed.** A run's result is computed from its inputs; a
  test's output is observed under its conditions. A result that depends
  on more than its files names that state as an input (`world()`).

## Fixing bugs

For every bug found, ask: is there an architecture change (ideally a
simplification) that would have made this bug less likely? If there is,
make that change instead of, or as well as, the local fix, and say in
the commit message which kind of bug it rules out.

## Gotchas

- The kernel never touches FP/SIMD registers, and traps don't save them.
  Code that uses them runs inside `simd::with`, and `xtask test` rejects
  any other; `--fp-save-always` is the diagnostic (`simd` module docs).
- A process's or program's state (`StateRef`, from `state()` or
  `ctx.process()`) panics if taken twice at once. Keep it in a short
  scope, never across calls back into the kernel.
- Never make a `virtio-drivers` transport just to look at a device:
  dropping one resets it (`virtio::devices`, `Slot::transport`).
- A device's interrupt only makes the devices due a poll; the idle
  duty's core polls them if it sleeps, else whoever lets go of the
  kernel lock (`subsystem::poll_if_due`). A connection the kernel serves
  makes them due when a program changes it (`subsystem::poll_soon`).
- Handlers never wait: they call `ctx.block(..)`, and open files return
  `EAGAIN` for `purebin_posix::fd::Open::or_wait` to block on. Kernel
  code runs with interrupts masked and is never preempted (`irq`,
  `thread`).
- The kernel uses every core QEMU gives it (xtask: `-smp` = the host's
  cores). A trap takes its thread's domain's lock; page faults and the
  handlers on `local_list.rs` run under it alone, any other handler takes
  the kernel lock too (`cores` module docs: the locks and their order).
  A handler goes on that list only if it touches nothing but the calling
  process; one with a path that needs more calls `ctx.kernel_lock()?`
  first. A process's threads run on several cores at once (their
  traps take turns on its domain's lock; `mmu` module docs: page tables
  changed under them); one idle core has the idle duty (devices,
  `Subsystem::idle`, the decision in `thread::pick`), under the kernel
  lock.
- While no thread can run, the subsystems act (`Subsystem::idle`; the
  graph's evaluator steps there, `purebin_run::graph`). `thread::pick` is
  the one place that decides to go on, exit, report a deadlock or stop
  behind a failure; the `thread` and `goals` module docs describe it.
- Program memory is only copied, never a Rust reference (its other
  threads write it on other cores): `Ctx::read_user_bytes` and kin,
  `UserPtr::fill_from`/`drain_to`, which validate and copy shared pages
  before a write (`mmu` module docs).
- RAM is `mmu::RAM_SIZE` (24 GiB), which must match xtask's `-m 24G`.
- The kernel has one 256 KiB stack per core, with a guard page
  (`trap::TrapStack`).
  Don't build big structs on it; initialize them in place.
- Every directory under `programs/` must be a crate (`programs/.cargo` is
  excluded); a stray folder there breaks all cargo commands.
- The ready-made handler list (`ready_list.rs`) holds strings only
  (`ready` module docs).
- Items one crate needs from another but harnesses shouldn't use are
  `#[doc(hidden)] pub`.
- `nr.rs` is generated; don't edit its numbers.
