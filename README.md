# purebin

> [!WARNING]
> This project is very much a work in progress. Many parts of it,
> this README included, have not been reviewed and cleaned up by me yet.

**Every binary a pure function.**

Tiny per-program kernels (Rust, AArch64, QEMU `virt`) that each run one
Linux binary: static, or dynamically linked with its libraries as files.
You don't implement Linux; you implement exactly the syscalls this binary
makes, with whatever shortcuts are safe for it.

A kernel is defined by its **harness**: `programs/<name>/src/main.rs`,
the Rust code (`setup`) that says which programs run, which syscalls each
one may make and how they are answered, which files exist, and how the
programs are wired together. Like an LLM's harness, it decides what the
program can see and do. Everything about a kernel is in its harness.

The purpose: run tools (`npm install`, a compiler, a bundler) as
hermetic actions, like a build system's. Each has explicit inputs and
outputs, and is computed again only when its inputs changed. Being
explicit is also the security story: a program's syscall table is its
permission model, written as code and reviewable line by line, and
agents extend it. Execution itself needn't be deterministic: an
action's output is its deterministic part (an exported tree without
mtimes, a summary without durations), and that projection is part of
the action's definition.

Programs see the real time and real randomness, as on Linux. purebin
doesn't make a program reproducible: the harness makes the part of a
result the cache keeps deterministic (that projection, a seed or a
fixed date it gives the program, an input it names), and a program that
must be reproducible as a whole has to cooperate (`SOURCE_DATE_EPOCH`, a
seed it takes). There is no time zone file: local time is UTC unless
`TZ` is set.

Needs, on a Mac (Homebrew): rustup, qemu, podman (for its gvproxy:
kernels that connect out, use the action cache or have ports reachable
from the host), bazel-remote (the action cache), and Xcode's command
line tools (clang, for C in the binaries' dependencies). rustup is keg-only:
put `/opt/homebrew/opt/rustup/bin` on the `PATH` if `cargo` is missing.
On Linux (KVM where `/dev/kvm` opens, for kernels of the host's
architecture; GCE gives it on Intel machines with nested
virtualization): rustup, QEMU (`qemu-system-aarch64`, and
`qemu-system-x86_64` for x86_64 kernels), gvproxy (Fedora:
`gvisor-tap-vsock`; Debian 13's 0.8.1 lacks `-subnet`: use upstream's
release binary, 0.9.1 works), clang, and bazel-remote's release binary
on the `PATH`. The
`Containerfile` is all of it, on Fedora (its comments say how to run
the suite in it, also on a Mac in a Podman machine). `cargo doc` in `crates/purebin-all` builds the docs of every
crate: what a harness uses is explained there, and this guide points to
it. Deferred improvements: `docs/IDEAS.md`; how the Rust is written:
`docs/CONVENTIONS.md`.

## Principles

The `purebin-machine` crate's docs state the goal and the principles;
the two that most often decide a change:

- **Code, not configuration.** Kernels are configured only by their Rust
  code (`setup`). xtask options only choose how to run (`--emulate`,
  `trace --only`); improve the library API instead of adding options or
  config files.
- **Computed or observed.** A run's result is computed from its inputs; a
  test's output is observed under its conditions. A result that depends
  on more than its files names that state too
  (`tool.depends_on(world())`).

## The loop

```bash
cargo xtask new <name> path/to/prog.rs  # scaffolds programs/<name>/ (and builds it)
cargo xtask run <name>                  # stops at the first missing syscall
# add the handler it suggests to programs/<name>/src/main.rs, run again, repeat
```

Tip: start `setup` from the closest existing program's `src/main.rs` (C,
Rust, file reading, SQLite...) instead of from empty; it saves several runs.

A stop looks like this:

```
[kernel] STOP: unimplemented syscall brk#214(0x0)
[kernel]   at pc 0x2127e4 <__malloc_alloc_meta+0x1b0>, lr(x30) 0x2126d8 <__malloc_alloc_meta+0xa4>
[kernel]   ready-made handler: p.syscall(nr::BRK, purebin_posix::mem::brk);
[kernel]     (grows up to 64 MiB past the image; shrinking zeroes the released pages)
[kernel]   or call p.permissive() to return -ENOSYS for every unimplemented syscall
```

- `name#number(args)` shows only the syscall's real arguments. Paths and
  `write` buffers are shown in quotes; other pointers are shown as addresses.
- `xtask` adds `<function+offset>` to addresses using the binary's symbol
  table. `lr` is usually the caller of the libc wrapper: it tells you
  *why* the program makes this call. Keep symbols in binaries (strip
  debug info only).
- **Output may be missing at a stop.** stdout is never a terminal here, so
  libc buffers it: lines the program printed but hadn't flushed yet are
  lost when the kernel stops. Use `cargo xtask trace <name>` to see the
  actual `write` calls.

A handler that exists can still refuse a call it deliberately doesn't
serve (an unknown `fcntl` command): it prints `[kernel] UNSUPPORTED: ...`
with the call site and aborts the program's run (exit code 104 for a
program started at boot). Such a run is no result, so it isn't cached or
retried until what it read changes. Write a custom handler for that case.

### When the program prints an error instead of stopping

A handler can also return an error, and the program may
report it in its own words (SQLite: "disk I/O error", esbuild: "Could not
resolve"). Check, in order:

1. The syscall summary at exit (below): which syscalls failed, with which
   errnos, and which system files (`/proc/...`, `/etc/...`) the program
   looked up that the kernel doesn't provide. Many failures are normal
   probes (Go reads `/proc/self/cgroup`); look for one that fits the error.
2. `cargo xtask trace <name>` (`--only=openat,newfstatat` to narrow it):
   look for negative results (`= -2 (ENOENT)`) just before the error.

### Testing it

```bash
# programs/<name>/expected.txt   exact stdout
# programs/<name>/expected_exit  exit code, if not 0
cargo xtask test <name>          # or every program: cargo xtask test
```

Output that differs by architecture goes in `expected.<arch>.txt`
(`expected_exit.<arch>`), which overrides `expected.txt` there.

`expected_files/` holds files the program must write (exported with
`files.export`), `expected_log` lines the kernel's log must have (what
only the log says: why it stopped), `expected_absent` symbol prefixes
the kernel must not contain (a kernel doesn't carry subsystems it doesn't create:
`programs/hello-asm`); xtask's module docs describe each. Write every
shortcut down in `programs/<name>/NOTES.md`, so a later change to the
binary doesn't silently break an assumption.

### The syscall summary

Every run ends with a summary on stderr: each syscall the program made,
how often, and which handler answered it, i.e. which shortcuts the result
depends on. Its last line is the kernel's runtime since boot
(`[kernel] ran for 1.234 s`).

```
[kernel] syscall summary: 192 calls of 19 kinds, 22 failed, 0 UNSUPPORTED
[kernel]   fcntl                  43  fds.fcntl() (F_DUPFD, close-on-exec kept, ...)
[kernel]   newfstatat             38  files.newfstatat() (files and directories 0755, ...)  [20 failed: ENOENT]
[kernel]   mprotect               24  purebin_posix::ignore (does nothing: all pages stay read/write/execute)
[kernel]   registered but never called: lseek write readv
[kernel]   system files looked up but not provided (add them to a file system if needed): /etc/passwd
```

Use it to write NOTES.md (every handler listed is a behavior the program
relies on) and to find a kernel limitation behind an error message.
"Never called" doesn't mean "never needed": error paths or other inputs
may use them. A kernel may leave the syscalls out
(`k.no_syscall_summary()`), keeping its subsystems' lines.

### Exit codes

The program's own code is what `setup` returns. The kernel's own
(101 panic or fault, 102 STOP, 103 deadlock, 104 run aborted, 105
stopped behind a failure, 128 + signal for a crash) are explained on
`purebin_machine::exit`.

A crash prints the decoded fault ("data abort (write), translation fault at
level 2"), the fault address, pc (with function name), sp and all
registers. To see the instructions: `llvm-objdump -d --start-address=<pc>
bin/<file>.<arch>` (in `$(rustc --print sysroot)/lib/rustlib/<host>/bin/`).

## Commands

- `cargo xtask new <program> <source.rs>`: scaffolds a program's kernel
  (its `user/`, built).
- `cargo xtask run <program>`: builds and boots it in QEMU; xtask exits
  with the kernel's exit code. `<program>` may be a path to a kernel's
  crate elsewhere, a workspace of its own using purebin's crates by path
  (`cargo xtask run ../project/harness`). `name=value` after it gives a
  kernel argument, only for names the kernel declares (`kernel_arg!`);
  they aren't part of the kernel's identity. `--no-build` boots the kernel
  the last build made, as it is (a CI job that caches the image).
- `cargo xtask build <program>`: only builds it, as `run` would (and
  checks it for FP code).
- `cargo xtask trace <program> [--only=futex,clone]`: the same, logging
  every syscall with its result (or just those syscalls' lines).
- `cargo xtask test [program...]`: builds, boots and compares with the
  expectations, up to 8 kernels at once, after the host tests
  (`cargo test -p purebin-graph -p purebin-duty -p purebin-cache-format
  -p xtask` runs just those). `programs/bench*` have no `expected.txt`: benchmarks, not tests.
- `run`, `trace` and `test` use the host's hypervisor where there is
  one (HVF on a Mac with Apple Silicon, KVM on arm64 Linux), else they
  emulate the CPU. `--emulate` asks for emulation (instruction tracing,
  a second check), `--accel` insists on the hypervisor;
  `--release` builds with the release profile (the default is debug).
- `--arch=aarch64|x86_64` builds the kernel and its programs' binaries
  for that architecture; the default is the host's, and `test` without
  it covers only that one. x86_64 kernels run on QEMU's `microvm`,
  emulated on a Mac.
- `--bucket-only`: the action cache is its Google Cloud Storage bucket
  alone (`host_cache!(gcs: ..)`), read and written by the kernel itself,
  with no bazel-remote: for a machine whose disk is gone after the run,
  such as CI's (`purebin_cache`'s docs). Its access token is
  `GOOGLE_OAUTH_ACCESS_TOKEN` if set, else gcloud's.

## The setup function

A kernel depends on the crates it uses, so its `Cargo.toml` shows what
it can do at all (no `purebin-net`, no network code). Harnesses name
every crate by its name (`purebin_posix::fs::Tree`).

```rust
use purebin_machine::{Errno, Failure, Kernel};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(purebin_machine::include_aligned!("../bin/hello"), &["hello"]); // ELF, argv
    p.env(&["HOME=/"]);                                     // optional

    // Subsystems, only if the program needs them (see "Subsystems" below).
    let root = purebin_posix::fs::Tree::empty()                       // the files at /: a tree
        .file("/data/in.txt", include_bytes!("../files/in.txt"));
    let fds = purebin_posix::fd::Fds::new(p);                         // stdin, stdout, stderr
    fds.stdin(include_bytes!("../files/input.txt"));        // optional (or b"...")
    let files = purebin_posix::fs::Files::new(fds, root);             // paths; root at /

    purebin_machine::syscalls!(p, {                                 // the syscall table
        OPENAT     => files.openat(),                       // ready-made, bound
        READ       => fds.read(),
        WRITE      => fds.write(),
        EXIT_GROUP => purebin_posix::process::exit,                   // ready-made, plain
        MPROTECT   => purebin_posix::ignore,                          // shortcut: returns 0
        IOCTL      => |_ctx, _args| Err(Errno::ENOTTY),     // custom closure
        UMASK      => my_umask,                             // custom fn (below)
    });
    p                                                       // the output: p's exit status
}

purebin_machine::handler! {
    /// `umask(mask)`: shortcut, every file is 0755 so the mask never matters.
    fn my_umask(_ctx, _mask: u32) -> SysResult {
        Ok(0o022)
    }
}
```

- **Say what to compute.** The kernel's output is its exit code: what
  `setup` returns, a future of it as a result, `Ok(())` or a `Failure`
  (`purebin_machine::exit`: `?` stops at the first). `p` is a process's
  exit status,
  `purebin_run::wait(run)` a graph's. `k.serve(..)`
  names a server. `purebin_machine::exit_code`'s docs show the forms
  (`purebin_run::first_failure`, an `async` block of steps) and when a
  program must be a tool's run rather than a process started at boot. A consumer of a failed run's
  output waits forever, so name the producer in the code too
  (`first_failure(&[build, run])`), or the kernel stops with 105.
- One line per syscall, `nr::` implied (`p.syscall(nr::READ, fds.read())`
  is the same). To replace a ready-made handler, change the function on
  its line. Helpers that set up a kind of program are plain functions
  taking `p`.
- A custom handler is a `handler!` (typed arguments,
  `purebin_machine::args`; `crates/purebin-posix/src/` has many examples),
  a plain `fn(ctx: &mut Ctx, args: [u64; 6]) -> SysResult`, or a closure
  for one-liners. It returns what the *raw* syscall returns, not the libc
  wrapper (raw `getcwd` returns the length), or `Err(Errno::...)`. It
  reads and writes program memory through `Ctx` and `UserPtr`, and never
  waits itself: it blocks on a key for another program (`ctx.block`), or
  waits for a future for something that ends without the program, a
  file's bytes (`ctx.wait`, `ctx.run_again_after`;
  `purebin_machine::thread`'s docs: waiting).

## Subsystems

Handlers that need state (open files, paths, epoll instances) belong to a
*subsystem instance*, created in `setup`; its methods return the
handlers. A kernel only contains the subsystems it creates.

| Instance | Created with | Handlers |
|---|---|---|
| file descriptors | `let fds = purebin_posix::fd::Fds::new(p);` | `fds.read()`, `write`, `readv`, `writev`, `pread64`, `pwrite64`, `lseek`, `close`, `dup`, `dup3`, `fcntl`, `fstat`, `ftruncate`, `getdents64`, `fsync`, `mmap` (files too) |
| files by path | `let files = purebin_posix::fs::Files::new(fds, root);` | `files.openat()`, `newfstatat`, `statx`, `faccessat`, `mkdirat`, `unlinkat`, `renameat`, `symlinkat`, `readlinkat`, ... |
| eventfd, epoll | `let poll = purebin_posix::poll::Poll::new(fds);` | `poll.eventfd2()`, `poll.register_epoll(p)`, `ppoll`, `pselect6` |

- A program that only prints needs none: `purebin_posix::console::write` and
  `writev` know fds 1 and 2 by number. Use `fds.write()` once the program
  opens files, reads stdin, or redirects fd 1 (`dup2`).
- Name the instances `fds`, `files` and `poll`: stop reports suggest
  bound handlers by those names, with the line that creates the instance.
- Files: the root is a tree, `purebin_posix::fs::Tree::empty().file(..).dir(..)`;
  `purebin_posix::fs`'s docs hold the model: trees, variables, and the
  layer a program writes in.

## Channels to the Mac

A kernel declares what it needs from the Mac with macros, and xtask sets
up only what a kernel links (xtask's module docs: what each gets):

- `host_dir!`: a directory on the Mac as an input, kept up to date
  (`purebin_host`).
- `outbound!`: destinations programs may connect to; `host_cache!`: the
  action cache, bazel-remote on the Mac (or its bucket alone:
  `--bucket-only`); `host_port!`: a port reachable
  from the Mac, at the same number on its 127.0.0.1 (xtask prints the
  URL). All three go through gvproxy, whose connections are the Mac's
  own.
- `kernel_arg!`: a `name=value` given to `xtask run`.

Program fd 1 is QEMU's stdout, what tests compare; fd 2 and `klog!` are
its stderr.

## Ready-made handlers

The list, each with its shortcut in one line, is `ALL` in
[`crates/purebin-machine/src/ready_list.rs`](crates/purebin-machine/src/ready_list.rs),
grouped by topic. Read it when planning a kernel. The same note appears
in stop reports under each suggested handler, and in the summary. One
handler can serve several syscalls (`purebin_posix::ignore` for `MUNMAP`,
`MPROTECT`, `MADVISE`, ...). A handler useful to other programs goes into
the library (`purebin_machine::ready`'s docs say how).

Handler sets register the entries that reach nothing beyond the process
(`purebin_posix`'s crate docs): `process::startup`, `mem::heap` or
`fd::heap`, `fd::io`, `fs::go` for a static Go program, and `fs::glibc`
for a dynamically linked glibc program (`process::glibc_threads` with
threads). `fs::writes` (working in its files) and `process::root` (its
ids) are common too; `purebin_node::Node::syscalls` and `forked`,
`purebin_net::Sockets::register` and `register_tcp` are their crates'. The harness's own table lists only what its sets don't have.
For a kind of program, the closest harness in `programs/` shows the rest.

## Choosing a shortcut

Prefer the smallest behavior that keeps *this* program correct:

- A syscall whose result the program ignores: return `Ok(0)`.
- A query with a fixed answer (uid, terminal size): return a constant.
- Something the program can live without (signals, `madvise`): `Ok(0)`,
  or an error the program handles (check with `trace`).
- Anything the output depends on: implement it properly.

## Getting a binary

- A test program: a file `user/<name>.rs`, built by xtask with `rustc
  --target aarch64-unknown-linux-musl` (Rust's lld and bundled musl),
  `no_std`, calling musl's functions as a C program would, `printf`
  included (`programs/hello-c`; xtask's `user_bins` module: why).
- Rust with its standard library: a standalone Cargo project in `user/`
  (`programs/hello-rust/user/`).
- Go: built in the kernel by Go from the Nix store, a tool's run whose
  result is cached across tests (`programs/gostuff`; nothing is committed
  but the source).
- Existing programs: from the Nix store, a pinned store path and its
  closure (`purebin_fetch::nix`: `programs/nix-hello`, `programs/sqlite3`,
  `programs/esbuild`), one per system the kernel is built for
  (`purebin_fetch::pin!(aarch64: "...", x86_64: "...")`). A dynamically linked one runs as on Linux: the
  kernel loads it and the loader it names, which maps the libraries, all
  files (`purebin_posix::fs::glibc`).
- Binaries aren't committed: xtask builds `bin/` from `user/` whenever
  the source changed, one binary per architecture (`bin/x.aarch64`).
  They're embedded with `purebin_machine::include_aligned!("../bin/x")`,
  which takes the kernel's architecture's; large is fine, since pages
  are mapped in place and copied on write. Another program's binary is
  embedded by its path (`"../../codegen/bin/gen"`). A kernel whose
  program has no binary for the architecture (source for one
  architecture only) fails with the build's error.
- Every directory under `programs/` must be a crate (`programs/.cargo` is
  excluded): a stray folder there, even one staged before `xtask new`,
  breaks all cargo commands.

## Several programs, and what connects them

A kernel can run several programs, each with its own address space,
syscall table and descriptors (`k.program` again, its own `Fds`), side by
side, on all the cores. They share only what their handlers
share. Programs whose codes all count are tool runs, waited for
together (`purebin_run::first_failure(&[a, b])`).
Where to read on:

| To | Use | Example |
|---|---|---|
| pipe one program into another | a parent that makes the pipe (`pipe2`) and starts its children with its ends as their stdin and stdout (`purebin_posix::spawn`) | `programs/spawn` (a child's stdout, read by its parent) |
| connect over TCP, or from the Mac | `purebin_net` (`Net`, `Sockets`, `host_port!`) | `programs/sockets`, `programs/devserver-host` |
| start programs (`posix_spawn`, `fork`, `execve`) | `purebin_posix::spawn` (the harness decides each exec) | `programs/spawn`, `programs/git-clone` |
| a program that makes a tree from its inputs (a build step) | `purebin_run::Tool`, its inputs mounted (`tool.mount`), `.run`: a run, mounted by the next | `programs/devserver` (npm), `programs/cache-hits` |
| commands that change a tree one after another | a chain of runs, each one's input the last one's with its output over it (`purebin_posix::fs::overlay`) | `programs/git-clone` |
| an input the harness builds, edited while a program runs | `purebin_posix::fs::Source` | `programs/trees`, `programs/reads` |
| versions of an input, one after another (a test of what reruns) | `purebin_posix::fs::Source` set by setup's `async` block | `programs/devserver`, `programs/codegen` |
| read a host directory | `purebin_host::Host`, `host_dir!` (`host_dir!(path, git_files)`: only the files git lists) | `programs/hostfs` |
| a server, restarted when what it read changed | `tool.run` named with `k.serve`; its clients' runs depend on what it serves (`tool.depends_on(net.serving(port, run))`) | `programs/devserver` (its server) |
| keep runs up to date as their inputs change, for as long as the kernel runs (a watch mode) | `k.serve(purebin_run::keep(nodes))`: goals for good, which a served `wait` isn't once it answers | `programs/keep` |
| a run that depends on something that isn't a file (where a remote's branch points) | `tool.depends_on(value)`: part of its key, whatever it reads (`purebin_run::Value`, `world()`) | `programs/git-clone`, `programs/cache-hits` |
| keep an input's last good value when it fails | `purebin_posix::fs::last_ready(var)` | `programs/last-ready`, `programs/devserver` |
| reuse results across boots | `purebin_cache::open` (`cache.use_for_runs()`: the engine of every run) | `programs/cache-hits` |
| run a tool per item of a tree | `purebin_map::Map` | `programs/codegen` |
| a chain of runs per item (one's output another's input) | `purebin_map::Map`, `Tool`, `Graph` | `programs/map-chain` |
| many heavy runs (Node's: a dozen threads each) | `tool.max_executions(n)`: the rest wait | `programs/run-limit` |
| an input read in thousands of places that changes as a whole (`node_modules`) | `fs::cache_as_one(var)`: its reads one entry, its tree's identity (no contents needed to decide) | `programs/cache-as-one`, `programs/as-one-hit` |
| a long startup, the same for every run (Node loading a build tool) | `tool.start(args)`: a run's arguments read from fd 3; the startup stops at that read, made again when what it read changes, and executions continue clones of it; a `start` below another continues its startup (a configuration per project) | `programs/snapshot` |
| a program from the Nix store | `purebin_fetch::nix` | `programs/nix-hello` |
| a git repository's tree | `purebin_git::Git` | `programs/git-tree`, `programs/checkout-key` |
| a file pinned by hash | `purebin_fetch::download` | |
| report once the output is known, steps one after another | setup returning an `async` block (`purebin_run::wait`, `p.await`) | `programs/child-reads`, `programs/nix-hello` |
| wait for nodes of the harness's own, then read them | `purebin_run::until(nodes).await` | `programs/batched-asks`, `programs/cache-trees` |
| watch it live | `purebin_dashboard`, `purebin_dashboard_files` | `programs/devserver-host` |

Work runs on demand: a value (an output, a map's tree, a checkout, a
store path) is made only when a run that's needed mounts it, and a run
that mounts one executes once it's there. The model is in
`purebin_graph`'s docs. The dev-server scenario shows most of it at once:

```rust
cache.use_for_runs();                                    // runs answered from the cache when they can be
let npm = node.npm_tool(k, None).mount("/app", app); // npm, its project at /app (a Source)
let deps = npm.install(&["--prefix", "/app"]);             // npm ci, its output what it wrote
let node_modules = deps.output().at("/app/node_modules");  // that directory, as a variable
let server = node.tool(k)                                  // Node, the store mounted at /nix/store
    .mount("/app", app)
    .mount("/app/node_modules", purebin_posix::fs::last_ready(node_modules))
    .setup(setup)                                          // its own syscall lines (sockets)
    .run(&["/app/server.js"]);
k.serve(purebin_run::wait(server));                          // starts once deps has its result; restarts when what it read changed
```

Only what a program actually read counts: an edit to a file nobody read
restarts nothing, and a tree recomputed to the same bytes restarts no
consumer.

## Layout

- `crates/`: the `no_std` library, one crate per layer (each depends only
  on the ones above it; a kernel depends on what it uses). Each crate's
  docs hold its model and say where to start.
  - `purebin-graph`, `purebin-duty`: the graph a kernel evaluates, and the
    idle duty's decisions (no dependencies; tested on the host).
  - `purebin-machine`: the machine processes run on (cores, memory,
    traps, threads, syscall dispatch); its docs hold the project's goal
    and principles.
  - `purebin-posix`: the POSIX handlers and subsystems a harness
    registers: descriptors, files and the model of inputs, processes.
  - `purebin-run`: the build engine on the graph: tools and their runs.
  - `purebin-net`: TCP between programs and with the Mac.
  - `purebin-cache`: the action cache on the Mac (and a Google Cloud
    Storage bucket behind it). `purebin-cache-format`: how it stores a
    tree as blobs and a manifest (no dependencies; tested on the host).
  - `purebin-host`: directories on the Mac as inputs.
  - `purebin-dashboard`, `purebin-dashboard-files`: the dashboard of runs.
  - `purebin-fetch`: files from the internet, pinned by hash (downloads,
    Nix store paths, a mirror).
  - `purebin-node`, `purebin-git`, `purebin-map`: Node and npm as tools,
    a repository's tree, a tool run per item.
  - `purebin-all`: every crate, for `cargo doc`.
- `programs/<name>/`: one crate per program: `src/main.rs` (the harness),
  `user/` (the binary's source, built into `bin/`), the expectations,
  `NOTES.md` (shortcuts taken), optional `files/` (data the harness
  embeds).
- `xtask/`: the host tool: builds programs and kernels, boots them in
  QEMU, and gives each kernel what its records ask for.

## Changing the library

- The kernel never touches FP/SIMD registers, and traps don't save them.
  Code that uses them runs inside `simd::with`, and `xtask test` rejects
  any other (`simd` module docs).
- Never make a `virtio-drivers` transport just to look at a device:
  dropping one resets it (`virtio::devices`, `Slot::transport`).
- A device's interrupt only makes the devices due a poll; the idle
  duty's core polls them if it sleeps, else whoever lets go of the
  kernel lock (`subsystem::poll_if_due`). A connection the kernel serves
  makes them due when a program changes it (`subsystem::poll_soon`).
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
- While no thread can run, the subsystems act (`Subsystem::idle`) and
  the kernel polls its goals, the futures setup returned and served: the
  graph's evaluator takes a step as a subsystem, and a pending
  `purebin_run::wait` answers once one moved nothing
  (`purebin_run::graph`). `thread::pick` is
  the one place that decides to go on, exit, report a deadlock or stop
  behind a failure; the `thread` and `goals` module docs describe it.
- RAM is `mmu::RAM_SIZE` (24 GiB), which must match xtask's `-m 24G`.
- The ready-made handler list (`ready_list.rs`) holds strings only
  (`ready` module docs).
- Items one crate needs from another but harnesses shouldn't use are
  `#[doc(hidden)] pub`.
- `arch/<arch>/nr.rs` is generated; don't edit its numbers. Each
  architecture is a module under `purebin-machine`'s `arch/` (its docs
  list what one has); the rest of the crate uses only those.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
