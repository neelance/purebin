# purebin

**Every binary a pure function.**

Tiny per-program kernels (Rust, AArch64, QEMU `virt`) that each run one
Linux binary: static, or dynamically linked with its libraries as files.
You don't implement Linux; you implement exactly the syscalls this binary
makes, with whatever shortcuts are safe for it. The goal and the
principles ("Code, not configuration"): the `purebin-machine` crate's
docs (`crates/purebin-machine/src/lib.rs`).

A kernel is defined by its **harness**: `programs/<name>/src/main.rs`,
the Rust code (`setup`) that says which programs run, which syscalls each
one may make and how they are answered, which files exist, and how the
programs are wired together. Like an LLM's harness, it decides what the
program can see and do. Everything about a kernel is in its harness.

Needs (Homebrew): rustup, qemu, podman (for its gvproxy: kernels that
connect out or use the action cache), bazel-remote (the action cache);
for ports reachable from the Mac, vmnet-helper (below). rustup is
keg-only: put `/opt/homebrew/opt/rustup/bin` on the `PATH` if `cargo` is
missing. The Rust targets come from `rust-toolchain.toml`:
`aarch64-unknown-none-softfloat` (kernels) and `aarch64-unknown-linux-musl`
(test programs). The crates and where to start in each: "Layout", at
the end; deferred improvements: `docs/IDEAS.md`. `cargo doc` in
`crates/purebin-all` builds the docs of every crate: what a harness uses
is explained there, and this guide points to it.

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
[kernel] STOP: unimplemented syscall mmap#222(0x0, 0x1f000, 0x3, 0x22, -1, 0x0)
[kernel]   at pc 0x1016bc0 <mmap+0xa0>, lr(x30) 0x1016550 <heap.PageAllocator.map+0xbc>
[kernel]   ready-made handler: p.syscall(nr::MMAP, purebin_posix::mem::mmap);
```

- `name#number(args)` shows only the syscall's real arguments. Paths and
  `write` buffers are shown in quotes; other pointers are shown as addresses.
- `xtask` adds `<function+offset>` to addresses using the binary's symbol
  table (Rust and C++ names are demangled). `lr` is usually the caller of
  the libc wrapper: it tells you *why* the program makes this call. Keep
  symbols in binaries (strip debug info only).
- **Output may be missing at a stop.** stdout is never a terminal here, so
  libc buffers it: lines the program printed but hadn't flushed yet are
  lost when the kernel stops. Use `cargo xtask trace <name>` to see the
  actual `write` calls.

`cargo xtask trace <name>` logs every syscall with its result. Traces of
big runtimes are long (Go: ~700 calls); `--only=futex,clone,epoll_pwait`
keeps just those syscalls' lines (with their `woken`/`timed out` lines)
and everything that isn't a trace line.

### When the program prints an error instead of stopping

A handler that *exists* can still return an error, and the program may
report it in its own words (SQLite: "disk I/O error", esbuild: "Could not
resolve"). Check, in order:

1. `[kernel] UNSUPPORTED: ...` lines on stderr. Ready-made handlers print
   one when the program asks for something they deliberately don't do
   (an unknown `fcntl` command). Write a custom handler for that case.
2. The syscall summary at exit (below): which syscalls failed, with which
   errnos, and which system files (`/proc/...`, `/etc/...`) the program
   looked up that the kernel doesn't provide. Many failures are normal
   probes (Go reads `/proc/self/cgroup`); look for one that fits the error.
3. `cargo xtask trace <name>` (`--only=openat,newfstatat` to narrow it):
   look for negative results (`= -2 (ENOENT)`) just before the error.

### Testing it

```bash
# programs/<name>/expected.txt   exact stdout
# programs/<name>/expected_exit  exit code, if not 0
cargo xtask test <name>          # or every program: cargo xtask test
```

- `programs/<name>/expected_absent` lists symbol prefixes the kernel must
  not contain (one per line, `#` comments), e.g. `purebin_posix::poll::`:
  a kernel doesn't carry subsystems it doesn't create (`programs/hello-asm`).
- Files the program writes live in guest RAM. `files.export("/out/report.txt")`
  copies one to the host at exit (straight out of guest RAM over QMP: 100
  MiB in about half a second), into `target/purebin-files/<name>/`;
  `xtask test` compares each file of `programs/<name>/expected_files/` with
  the export at the same path. `files.export_tree(dir)` sends a whole tree
  plus a listing (`programs/devserver`). A kernel with exports waits for
  xtask to copy them: run it through `cargo xtask`, not plain QEMU.
- Write every shortcut down in `programs/<name>/NOTES.md`, so a later
  change to the binary doesn't silently break an assumption.

### The syscall summary

Every run ends with a summary on stderr: each syscall the program made,
how often, and which handler answered it, i.e. which shortcuts the result
depends on.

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
may use them. Provide a missing system file with `root.file` if the
program needs its contents.

### Exit codes

The program's own code is what `k.exit_code` names. The kernel's own
(101 panic or fault, 102 STOP, 103 deadlock, 104 run aborted, 105
stopped behind a failure, 128 + signal for a crash) are explained on
`purebin_machine::exit`.

A crash prints the decoded fault ("data abort (write), translation fault at
level 2"), the fault address, pc (with function name), sp and all
registers. To see the instructions: `llvm-objdump -d --start-address=<pc>
bin/<file>` (in `$(rustc --print sysroot)/lib/rustlib/<host>/bin/`).

## Commands

- `cargo xtask new <program> <source.rs>`: scaffolds a program's kernel
  (its `user/`, built).
- `cargo xtask run <program>`: builds and boots it in QEMU; xtask exits
  with the kernel's exit code. `<program>` may be a path to a kernel's
  crate elsewhere, a workspace of its own using purebin's crates by path
  (`cargo xtask run ../project/harness`). `name=value` after it gives a
  kernel argument, only for names the kernel declares (`kernel_arg!`,
  `purebin_machine::kernel_args`); they aren't part of the kernel's
  identity.
- `cargo xtask trace <program> [--only=futex,clone]`: the same, logging
  every syscall (or just those).
- `cargo xtask test [program...]`: builds, boots and compares stdout, the
  exit code and the other expectations. It runs `purebin-graph`'s and
  `purebin-duty`'s host tests first, builds every kernel, then boots up
  to 8 at once, results in name order. `cargo test -p purebin-graph -p
  purebin-duty -p xtask` runs just the host's tests (the graph's rules,
  the idle duty's, host directories' trees). `programs/bench*` have no
  `expected.txt`: benchmarks, not tests.
- `run`, `trace` and `test` add `<function+off>` to `pc`/`lr` addresses
  in kernel reports, and use the Mac's hypervisor (HVF) where there is
  one (Apple Silicon), else they emulate the CPU. `--emulate` asks for
  emulation (instruction tracing, a second check), `--accel` insists on
  HVF (what each mode offers: xtask's module docs).
- `--release` builds with the release profile; the default is debug.
  `--fp-save-always` is a diagnostic build that saves the programs'
  FP/SIMD registers on every trap (the `simd` module docs).
- The suite, debug: ~13 s accelerated, ~110 s emulated (18 cores). The
  longest test, `git-clone`, takes ~5 s, mostly the network to GitHub;
  `gostuff`, whose binary Go from the Nix store builds in the kernel,
  ~1 s once that build is cached, ~10 s accelerated and ~2 min emulated
  the first time on a machine.
- Program crates build only for `aarch64-unknown-none-softfloat`; plain
  `cargo build` at the root builds just `xtask`.

## The setup function

A kernel depends on the crates it uses, so its `Cargo.toml` shows what
it can do at all (no `purebin-net`, no network code). Harnesses name
every crate by its name (`purebin_posix::fs::Tree`).

```rust
use purebin_machine::{Errno, Kernel};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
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
    k.exit_code(p);                                         // the output: p's exit status
}

purebin_machine::handler! {
    /// `umask(mask)`: shortcut, every file is 0755 so the mask never matters.
    fn my_umask(_ctx, _mask: u32) -> SysResult {
        Ok(0o022)
    }
}
```

- **Say what to compute.** The kernel's output is its exit code, from
  one job: `k.exit_code(p)`, a process's exit status, or
  `k.exit_code(purebin_run::evaluate(run))`, a graph's. `k.serve(..)`
  names a server. `purebin_machine::exit_code`'s docs show the forms
  (`first_failure`, `phases`) and when a program must be a tool's run
  rather than a process started at boot. A consumer of a failed run's
  output waits forever, so name the producer in the code too
  (`first_failure(&[build, run])`), or the kernel stops with 105.
- `p` is the program's handle (`purebin_machine::Process`): its syscall
  table, `p.env`, `p.stack_size`, and `p.permissive()` to see how far a
  program gets (don't ship it).
- One line per syscall, `nr::` implied (`p.syscall(nr::READ, fds.read())`
  is the same). To replace a ready-made handler, change the function on
  its line. Registering a syscall twice panics at boot. Helpers that set
  up a kind of program are plain functions taking `p`.
- Custom handlers, three forms:
  - **`handler!` (preferred):** typed arguments (`purebin_machine::args`;
    `crates/purebin-posix/src/` has many examples).
  - A plain `fn(ctx: &mut Ctx, args: [u64; 6]) -> SysResult`.
  - A closure for one-liners. It may capture up to 16 bytes of `Copy`
    data, typically a subsystem instance: `move |ctx, args| my_read(fds,
    ctx, args)`.
- Return `Ok(value)` or `Err(Errno::...)`; the program sees `-errno`
  (`Errno(n)` for any Linux number). Return values follow the *raw*
  syscall, not the libc wrapper (raw `getcwd` returns the length).
- `Ctx` and `UserPtr` read and write program memory by copies
  (`read_into`, `write_from`, `to_vec`, `cstr`, `read`/`write` of a
  `Plain` value; `fill_from`/`drain_to` move a buffer to or from a file
  in chunks): `EFAULT` for unmapped addresses. `ctx.caller()` is the
  process making the call.
- Your own kind of descriptor (a fake device, a generated `/proc` file)
  is a type implementing `purebin_posix::fd::OpenFile`, installed by a custom
  handler with `fds.install(...)`; see `purebin_posix::fd`'s docs.
- A handler never waits: it calls `ctx.block(key, deadline, on_wake)`
  and returns, and another handler `thread::wake(key, n)`s it; see
  `purebin_machine::thread`.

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
  `files.mount`, `mount_read_only`, `ram_limit` and `purebin_posix::fs::Dev`
  do the rest. `purebin_posix::fs`'s docs hold the model: trees,
  variables, and the layer a program writes in.
- Output is the same every run: the clock starts at a fixed date
  (`purebin_posix::time`), there is no time zone file (local time is UTC
  unless `TZ` is set), and `AT_RANDOM` is fixed.

## Channels to the Mac

- A kernel declares what it needs from the Mac with macros:
  `host_dir!`, `outbound!`, `host_port!`, `host_cache!`, `host_entropy!`,
  `kernel_arg!`, built on `purebin_machine::record!`. A record is in the
  kernel exactly when the code declaring it is linked, so xtask sets up
  only what a kernel can use; xtask's module docs list what each record
  gets.
- Program fd 1 goes to the first UART (QEMU's stdout, what tests
  compare); fd 2 and `klog!` go to the second (stderr). The kernel exits
  by writing an exit marker there and powering off
  (`purebin_machine::console`), and xtask exits with the marker's code.
  There is no semihosting, so the same kernel runs emulated and
  accelerated.
- Outbound connections (`outbound!`) and the action cache (`host_cache!`)
  go through gvproxy, a network stack in a process on the Mac whose
  connections are the Mac's own. Under `xtask test` each boot's
  action-cache identity is its own, so tests never depend on earlier
  runs' records (`uses_cache` in xtask).
- Ports reachable from the Mac (`host_port!`) need vmnet-helper
  (Homebrew tap `nirs/vmnet-helper`, macOS 26+, no root). xtask prints
  each port's URL at `<program>.local`.
- Host directories (`host_dir!`) are hashed by xtask into Merkle trees
  and watched with FSEvents (`xtask/src/host_tree.rs`); xtask serves
  listings and files by hash to the kernel and sends new roots
  (`purebin_host::Host`).

## Ready-made handlers

The list, each with its shortcut in one line, is `ALL` in
[`crates/purebin-machine/src/ready_list.rs`](crates/purebin-machine/src/ready_list.rs),
grouped by topic. Read it when planning a kernel. The same note appears
in stop reports under each suggested handler, and in the summary. One
handler can serve several syscalls (`purebin_posix::ignore` for `MUNMAP`,
`MPROTECT`, `MADVISE`, ...).

Handler sets register the entries that reach nothing beyond the process
(`purebin_posix`'s crate docs): `process::startup`, `mem::heap` or
`fd::heap`, `fd::io`, and `fs::glibc` for a dynamically linked glibc
program. A syscall registered twice with a different handler panics, so
the harness's own table lists only what its sets don't have (the same
handler again is accepted).

Typical sets (see `programs/*/src/main.rs`):

- **Static musl C:** `startup`, plus `heap` if it allocates, `io` (or
  `WRITEV` → `purebin_posix::console::writev` without descriptors), then
  `OPENAT` etc. for files.
- **Dynamically linked glibc C:** `purebin_posix::fs::glibc(p, fds,
  files)`, then what the program does (`programs/nix-hello`).
- **glibc threads:** the glibc set plus `CLONE3` (`purebin_posix::thread::clone3`),
  `FUTEX`, `EXIT` (→ `purebin_posix::thread::exit_thread`), `GETTID`,
  `RT_SIGACTION`, `RT_SIGPROCMASK`, `MADVISE` (`purebin_node`'s table).
- **Node.js:** the glibc threads set plus clocks, identity (`CAPGET` →
  `purebin_posix::process::capget_none`, uids, `GETPID`, `READLINKAT` (its
  own path, `/proc/self/exe`: not there), `GETCWD`, `UNAME`, `SYSINFO`), `STATX` (its script
  and modules), libuv's event loop
  (`EPOLL_*`, `EVENTFD2`, `PIPE2`, `IO_URING_SETUP` → `purebin_posix::unavailable`),
  `PRCTL`, `FCNTL`, `IOCTL`. `purebin_node`'s `node.node_tool` makes a
  tool with what Node itself needs, its root and environment
  (`programs/devserver`).
- **npm:** `node.npm_tool` (its table, root, environment and flags): the
  Node set plus `GETGROUPS`, `MKDIRAT`, `PWRITEV`, `RENAMEAT`, `GETPPID`,
  sockets in its registry; installing adds `GETDENTS64`,
  `PREAD64`, `SYMLINKAT`, `UNLINKAT`, `FCHMODAT` (ignored), `UMASK`,
  `GETRUSAGE` (`programs/devserver`).
- **Reading files (musl stdio):** `OPENAT`, `READ`, `READV`, `LSEEK`, `CLOSE`.
- **Writing files (musl):** `OPENAT`, `WRITE`, `READ`, `LSEEK`, `CLOSE`,
  plus what the program does to them: `PWRITE64`/`PREAD64`, `FTRUNCATE`,
  `NEWFSTATAT`, `RENAMEAT`, `UNLINKAT`; `fopen("a")` adds `FCNTL`
  (`programs/files`).
- **SQLite:** the C set plus `OPENAT`, `FACCESSAT`, `FSTAT`, `NEWFSTATAT`,
  `FCNTL` (locks), `PREAD64`, `READ`, `READV`, `LSEEK`, `CLOSE`,
  `GETPID`, `GETUID`, `GETEUID`, `CLOCK_GETTIME`, `RT_SIGACTION`,
  `RT_SIGPROCMASK` (`programs/sqlite3`); writing adds `PWRITE64`, `FSYNC`,
  `UNLINKAT`, `FCHOWN`, `MREMAP` (`programs/sqlite3`).
- **Directories:** `OPENAT`, `GETDENTS64`, `NEWFSTATAT`, `MKDIRAT`,
  `UNLINKAT` (`AT_REMOVEDIR`), `CLOSE`, `LSEEK` for `rewinddir`; musl's
  `opendir` mallocs its buffer (`BRK`, `MMAP`).
- **Rust std (musl):** `SET_TID_ADDRESS`, `PPOLL`, `RT_SIGACTION`,
  `RT_SIGPROCMASK`, `SIGALTSTACK`, `BRK`, `MMAP`, `MUNMAP`, `MPROTECT`,
  `WRITE`, `EXIT_GROUP`; `GETRANDOM` for HashMap, `CLOCK_GETTIME` for
  `Instant`, `GETTID` if it panics. Files add `OPENAT`, `FCNTL`, `FSTAT`,
  `NEWFSTATAT`, `READ`, `CLOSE`.
- **musl pthreads:** the C set plus `MMAP`, `MPROTECT`, `MUNMAP`,
  `RT_SIGPROCMASK`, `CLONE`, `FUTEX`, `EXIT` (→
  `purebin_posix::thread::exit_thread`), `NANOSLEEP`/`SCHED_YIELD` if it sleeps or
  yields (`programs/threads`).
- **Go (static, `CGO_ENABLED=0`):** `SCHED_GETAFFINITY`, `OPENAT`, `READ`,
  `CLOSE`, `FCNTL`, `PRLIMIT64`, `MMAP`, `MUNMAP`, `MADVISE`, `PRCTL`,
  `RT_SIGACTION`, `RT_SIGPROCMASK`, `SIGALTSTACK`, `CLONE`, `GETTID`,
  `FUTEX`, `NANOSLEEP`, `CLOCK_GETTIME`, `WRITE`, `EXIT_GROUP`; timers add
  `EPOLL_CREATE1`, `EVENTFD2`, `EPOLL_CTL`, `EPOLL_PWAIT`; contention adds
  `SCHED_YIELD`, `TGKILL`, `GETPID`, `EXIT` (`programs/gostuff`). Go's `os`
  registers every fd with epoll (files get `EPERM`, as on Linux);
  `programs/esbuild` adds directory listing. The trace starts with ~190
  `mmap`/`prctl`/`munmap` calls: Go tries address hints above our 39-bit
  address space and falls back. Harmless.

If a handler would be useful to other programs, add it to the library:

1. a documented `pub fn` in `crates/purebin-posix/src/`, written with
   `handler!` (say what shortcut it takes);
2. an `r!(nr::..., module::handler, "note")` entry in `ALL` in
   `crates/purebin-machine/src/ready_list.rs`, so stop reports suggest it (and a
   line in the typical sets above, if it belongs to one);
3. for cases it deliberately doesn't handle (a kernel limitation, not a
   program mistake): `return Err(ctx.unsupported(Errno::EINVAL,
   format_args!("...")))`, so the refusal shows up as `UNSUPPORTED`
   instead of a silent error.

## Choosing a shortcut

Prefer the smallest behavior that keeps *this* program correct:

- A syscall whose result the program ignores: return `Ok(0)`.
- A query with a fixed answer (uid, terminal size): return a constant.
- Something the program can live without (signals, `madvise`): `Ok(0)`,
  or an error the program handles (check with `trace`).
- Anything the output depends on: implement it properly.

## Pitfalls in handlers and harnesses

- A process's or program's state (`StateRef`, from `state()` or
  `ctx.process()`) panics if taken twice at once. Keep it in a short
  scope, never across calls back into the kernel.
- Handlers never wait: they call `ctx.block(..)`, and open files return
  `EAGAIN` for `purebin_posix::fd::Open::or_wait` to block on. Kernel
  code runs with interrupts masked and is never preempted (`irq`,
  `thread`).
- Program memory is only copied, never a Rust reference (its other
  threads write it on other cores): `Ctx::read_user_bytes` and kin,
  `UserPtr::fill_from`/`drain_to`, which validate and copy shared pages
  before a write (`mmu` module docs).
- The kernel has one 256 KiB stack per core, with a guard page
  (`trap::TrapStack`): don't build big structs on it; initialize them in
  place.
- Every directory under `programs/` must be a crate (`programs/.cargo` is
  excluded); a stray folder there breaks all cargo commands.

## Getting a binary

- A test program: a file `user/<name>.rs`, built by xtask with `rustc
  --target aarch64-unknown-linux-musl` (Rust's lld and bundled musl),
  `no_std`, calling musl's functions as a C program would, `printf`
  included (`programs/hello-c`; xtask's `user_bins` module: why).
- Rust with its standard library: a standalone Cargo project in `user/` with its own `[workspace]`,
  `target = "aarch64-unknown-linux-musl"` and `linker = "rust-lld"`
  (`programs/hello-rust/user/`).
- Go: built in the kernel by Go from the Nix store, a tool's run whose
  result is cached across tests (`programs/gostuff`: `go build` with
  `CGO_ENABLED=0`, `-trimpath`; nothing is committed but the source).
- Existing programs: from the Nix store, a pinned store path and its
  closure (`purebin_fetch::nix`: `programs/nix-hello`, `programs/sqlite3`,
  `programs/esbuild`).
- Binaries aren't committed: xtask builds `bin/` from `user/` whenever
  the source changed (`xtask/src/user_bins.rs`). They're embedded with
  `purebin_machine::include_aligned!("../bin/x")`; large is fine, since
  pages are mapped in place and copied on write. A link in `bin/` to
  another program's binary is committed (`git add -f`: `bin/` is ignored).
- Don't stage anything in a new directory under `programs/` before
  `xtask new` (see "Pitfalls").

## Dynamically linked programs

A binary with a `PT_INTERP` runs as on Linux: the kernel loads the program
and the dynamic loader it names, which opens and maps the shared libraries
itself. So the loader and every library are files. glibc comes from the
Nix store (a pinned store path, fetched and checked by the kernel): its
closure at `/nix/store`, where its loader looks for the libraries, and
its `lib/` at `/lib`, where a binary built elsewhere names the loader.
They're the inputs of a tool's run, which executes once they're here (a
process started at boot can't wait for them):

```rust
let glibc = downloads.nix().closure(GLIBC);   // GLIBC: a pinned store path
let tool = purebin_run::Tool::new(k, "/bin/hello", &["/nix/store", "/lib"], |p, fds, files| {
    purebin_posix::fs::glibc(p, fds, files);  // the loader and glibc's start
    purebin_machine::syscalls!(p, { /* what the program does */ });
}).files("/bin", purebin_posix::fs::Tree::empty().file("/hello", purebin_machine::include_aligned!("../bin/hello")));
let run = tool.run(&[], &[glibc.store().into(), glibc.tree("lib").into()]); // /lib/ld-linux-aarch64.so.1
k.exit_code(purebin_run::evaluate(run));
```

- A library glibc hasn't shows as "error while loading shared
  libraries" (exit 127): take it from its store path too.
- Programs from the Nix store name their loader and libraries by store
  path: only `/nix/store` to mount (`programs/nix-hello`,
  `programs/sqlite3`). A binary built elsewhere names
  `/lib/ld-linux-aarch64.so.1`, as above.
- Reports name the file for addresses in a library
  (`pc 0x200017f770 (libc.so.6+0x9f770) <__ptmalloc_init+0x48>`).

## Several programs, and what connects them

A kernel can run several programs, each with its own address space,
syscall table and descriptors (`k.program` again, its own `Fds`), side by
side, on all the cores. They share only what their handlers
share. Programs whose codes all count are tool runs, merged in one
evaluated graph (`purebin_run::graph::first_failure(&[a, b])`).
Where to read on:

| To | Use | Example |
|---|---|---|
| pipe one program into another | a parent that makes the pipe (`pipe2`) and starts its children with its ends as their stdin and stdout (`purebin_posix::spawn`) | `programs/spawn` (a child's stdout, read by its parent) |
| connect over TCP, or from the Mac | `purebin_net` (`Net`, `Sockets`, `host_port!`) | `programs/sockets`, `programs/devserver-host` |
| start programs (`posix_spawn`, `fork`, `execve`) | `purebin_posix::spawn` (the harness decides each exec) | `programs/spawn`, `programs/git-clone` |
| a program that makes a tree from its inputs (a build step) | `purebin_run::Tool`, `tool.run`: a run, mounted by the next | `programs/devserver` (npm), `programs/cache-hits` |
| commands that change a tree one after another | a chain of runs, each one's input the last one's with its output over it (`purebin_posix::fs::overlay`) | `programs/git-clone` |
| an input the harness builds, edited while a program runs | `purebin_posix::fs::Source` | `programs/trees`, `programs/reads` |
| versions of an input, one after another (a test of what reruns) | `purebin_timeline::Timeline`, `purebin_timeline::steps` | `programs/devserver`, `programs/codegen` |
| read a host directory | `purebin_host::Host`, `host_dir!` (`host_dir!(path, git_files)`: only the files git lists) | `programs/hostfs` |
| a server, restarted when what it read changed | `tool.run` named with `k.serve`; `net.serving(port, run)`, an input of its clients' runs | `programs/devserver` (its server) |
| keep an input's last good value when it fails | `purebin_posix::fs::last_ready(var)` | `programs/last-ready`, `programs/devserver` |
| reuse results across boots | `purebin_cache::open` (`cache.use_for_runs()`: the engine of every run) | `programs/cache-hits` |
| run a tool per item of a tree | `purebin_map::Map` | `programs/codegen` |
| a chain of runs per item (one's output another's input) | `purebin_map::Map`, `Tool`, `Graph` | `programs/map-chain` |
| many heavy runs (Node's: a dozen threads each) | `tool.max_executions(n)`: the rest wait | `programs/run-limit` |
| an input read in thousands of places that changes as a whole (`node_modules`) | `fs::cache_as_one(var)`: its reads one entry, its tree's identity (no contents needed to decide) | `programs/cache-as-one`, `programs/as-one-hit` |
| a long startup, the same for every run (Node loading a build tool) | `tool.snapshot(args)`: a run's arguments read from fd 3; the process stops at that read, and executions continue clones of it | `programs/snapshot` |
| a program from the Nix store | `purebin_fetch::nix` | `programs/nix-hello` |
| a git repository's tree | `purebin_git::Git` | `programs/git-tree` |
| a file pinned by hash | `purebin_fetch::download` | |
| report once the output is known, runs one after another | `purebin_machine::exit_code::phases` | `programs/child-reads`, `programs/nix-hello` |
| watch it live | `purebin_dashboard`, `purebin_dashboard_files` | `programs/devserver-host` |

Work runs on demand: a value (an output, a map's tree, a checkout, a
store path) is made only when a run that's needed mounts it, and a run
that mounts one executes once it's there. The model is in
`purebin_graph`'s docs. The dev-server scenario shows most of it at once:

```rust
cache.use_for_runs();                                    // runs answered from the cache when they can be
let npm = node.npm_tool(k, None, &["/app"], |_, _, _| {}); // npm's tool, its project at /app
let deps = npm.install(&["--prefix", "/app"], &[app.into()]); // npm ci, its output what it wrote; app: a Timeline (or a host directory)
let node_modules = deps.output().at("/app/node_modules");  // that directory, as a variable
let server_tool = node.node_tool(k, &["/nix/store", "/app", "/app/node_modules"], setup); // Node: the store, the app, its modules
let server = server_tool.run(&["/app/server.js"], &[node.store().into(), app.into(), purebin_posix::fs::last_ready(node_modules).into()]);
k.serve(purebin_run::evaluate(server));                          // starts once deps has its result; restarts when what it read changed
```

Only what a program actually read counts: an edit to a file nobody read
restarts nothing, and a tree recomputed to the same bytes restarts no
consumer.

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

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
