# purebin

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

Needs (Homebrew): rustup, qemu, zig (to build C test programs), podman
(for its gvproxy: kernels that connect out), bazel-remote (the action
cache). Details
on the repository's layout and channels: `CLAUDE.md`; deferred
improvements: `docs/IDEAS.md`. `cargo doc` in `crates/purebin-all`
builds the docs of every crate: most of what a harness uses is
explained there.

## The loop

```bash
cargo xtask new <name> path/to/prog.c   # scaffolds programs/<name>/ (and builds it)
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

`run`, `trace` and `test` use the Mac's hypervisor where there is one;
`--emulate` emulates the CPU (instruction tracing, a second check: see
xtask's docs).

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

| Code | Meaning |
|---|---|
| program's own | what `k.exit_code` names: a process's exit status, or a graph's code (`purebin_run::evaluate`) |
| 101 | kernel panic or kernel fault (a bug in the kernel or a handler) |
| 102 | STOP: unimplemented syscall |
| 103 | DEADLOCK: every thread blocked without a timeout (each one's wait is printed) |
| 104 | a run the exit code comes from was aborted: the kernel couldn't give it an input (`Process::abort`) |
| 105 | stopped behind a failure: nothing can run and the exit code waits for an output whose producer failed (the failures are named) |
| 128 + signal | the program crashed: 132 illegal instruction, 133 `BRK`, 135 bus error, 139 segfault |

A crash prints the decoded fault ("data abort (write), translation fault at
level 2"), the fault address, pc (with function name), sp and all
registers. To see the instructions: `llvm-objdump -d --start-address=<pc>
bin/<file>` (in `$(rustc --print sysroot)/lib/rustlib/<host>/bin/`).

## The setup function

The library is split into crates; a kernel depends on the ones it uses,
so its `Cargo.toml` shows what it can do at all (no `purebin-net`, no
network code):

| Crate | What |
|---|---|
| `purebin-graph` | the graph a kernel evaluates (`Node`, `ExitCode`), its scheduler's step and goals (`Evaluator`); tested on the host |
| `purebin-machine` | the machine (and, in its crate docs, the project's goal and principles): `Kernel`, programs and processes, memory, traps, threads, the syscall table, reports, the jobs and the idle loop |
| `purebin-posix` | ready-made syscall handlers: files and trees, descriptors, pipes, poll, memory, processes, threads, time, `spawn` |
| `purebin-run` | tools and their runs (`Tool`, `Run`, the engine), and the graph's evaluator (`graph`, `purebin_run::evaluate`) |
| `purebin-net` | TCP between programs; ports from the host, outbound destinations |
| `purebin-cache` | the action cache (`purebin_cache::open`, `host_cache!`): runs' results reused when what they read is the same |
| `purebin-host` | host directories over 9P (`host_dir!`) |
| `purebin-fetch` | `download` (files pinned by hash), `nix` (store paths), `mirror` |
| `purebin-node` | Node and npm from the Nix store (`Node::v22`, `v24`, `v26`), a registry mirror for npm |
| `purebin-git`, `purebin-map` | a repository's tree (and git's syscall tables, `syscalls`); a tool run per item of a tree |
| `purebin-timeline` | a test in phases: versions of a tree, moved on by what observes them (`steps`) |
| `purebin-dashboard`, `purebin-dashboard-files` | the dashboard and file tree programs |

Harnesses name every crate by its name (`purebin_posix::fs::Tree`).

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
  one source: `k.exit_code(p)`, a process's exit status (it starts at
  boot, so what it mounts must be ready then: trees, a host directory),
  or `k.exit_code(purebin_run::evaluate(code))`, a graph's (a tool's run,
  several merged). A program that waits for what the graph computes (a
  Nix store path, another run's output) is a tool's run
  (`purebin_run::Tool`), and so are several programs whose codes merge:
  `purebin_run::graph::first_failure(&[a, b])` (known as soon as one
  failed), or `merge` with a function of your own. A run's output is
  ready only after a success: what consumes a failed one waits, so name
  the producer in the exit code too (`first_failure(&[build, run])`) to
  have its failure as the result; else the kernel stops with 105 and
  names it. Phases, one after another:
  `purebin_machine::exit_code::phases(&[a, b], |i, status| ..)`, each source
  begun once the one before it is known and reported, the code the
  last one's; one phase is a report once the code is known. `k.serve(..)` names a process or
  an evaluated run that runs for what it does (a server). A kernel with
  programs and no goal panics at boot.
- `p` is the program's handle: its syscall table, environment (`p.env`),
  stack size (`p.stack_size`, 8 MiB by default) and `p.permissive()`
  (every missing syscall returns `-ENOSYS`, logged, instead of stopping:
  to see how far a program gets; don't ship it).
- One line per syscall, `nr::` implied (`p.syscall(nr::READ, fds.read())`
  is the same). To replace a ready-made handler, change the function on
  its line. Registering a syscall twice panics at boot. Helpers that set
  up a kind of program are plain functions taking `p`.
- Custom handlers, three forms:
  - **`handler!` (preferred):** typed arguments taken from x0, x1, ... in
    order (trailing ones can be left out): `u64`, `usize`, `i64`, `u32`,
    `i32`, `FdNum`, `UserPtr<T>` (a checked pointer: `.read(ctx)`,
    `.write(ctx, v)`, for `u8` also `.bytes(ctx, len)`, `.cstr(ctx,
    max)`). See `purebin_machine::args`, and `crates/purebin-posix/src/` for many
    examples.
  - A plain `fn(ctx: &mut Ctx, args: [u64; 6]) -> SysResult`.
  - A closure for one-liners. It may capture up to 16 bytes of `Copy`
    data, typically a subsystem instance: `move |ctx, args| my_read(fds,
    ctx, args)`.
- Return `Ok(value)` or `Err(Errno::...)`; the program sees `-errno`
  (`Errno(n)` for any Linux number). Return values follow the *raw*
  syscall, not the libc wrapper (raw `getcwd` returns the length).
- `Ctx` reads and writes program memory safely (`user_bytes`,
  `user_bytes_mut`, `user_cstr`, `read_user`, `write_user`: `EFAULT` for
  unmapped addresses); `ctx.caller()` is the process making the call.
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
- Files: the root is a tree, `purebin_posix::fs::Tree::empty().file(..).dir(..)`
  (a value; embedded files copied on first write: a program writes in a
  layer over its root and mounts, empty at each run's start; what others
  use comes from a tool's run, its output), `files.mount(path,
  tree_or_var)` for more,
  `files.mount_read_only(path, fs)` where writes must fail (`EROFS`),
  `purebin_posix::fs::Dev` for `/dev/null`, `files.ram_limit(bytes)` to cap what a
  run writes. Parent directories of `.file` paths exist; give a program
  other directories it expects with `.dir`. Every file is executable
  (mode 0755: files have no `x` bit). See `purebin_posix::fs`'s docs.
- Time: the wall clock is 2026-01-01 00:00:00 UTC plus uptime, and there
  is no time zone (local time is UTC unless `TZ` is set), so output with
  dates is the same every run. `AT_RANDOM` is fixed too.

## Ready-made handlers

The list, each with its shortcut in one line, is `ALL` in
[`crates/purebin-machine/src/ready_list.rs`](crates/purebin-machine/src/ready_list.rs),
grouped by topic. Read it when planning a kernel. The same note appears
in stop reports under each suggested handler, and in the summary. One
handler can serve several syscalls (`purebin_posix::ignore` for `MUNMAP`,
`MPROTECT`, `MADVISE`, ...).

Sets of ready-made entries that reach nothing beyond the process, so
that the harness's own table lists only what says something about the
program (files, writes, pipes, processes, the network, time; not an
entry a set has: a syscall registered twice panics):
`purebin_posix::process::startup(p)` (`SET_TID_ADDRESS`,
`SCHED_GETAFFINITY`, `IOCTL`, `EXIT_GROUP`), `purebin_posix::mem::heap(p)`
(`BRK`, `MMAP`, `MUNMAP`), or `purebin_posix::fd::heap(p, fds)` for a
program that maps files too (`MMAP` → `fds.mmap()`: a dynamically linked
one), `purebin_posix::fd::io(p, fds)` (`READ`, `READV`, `WRITE`,
`WRITEV`, `LSEEK`, `CLOSE`).

Typical sets (see `programs/*/src/main.rs`):

- **Static musl C:** `startup`, plus `heap` if it allocates, `io` (or
  `WRITEV` → `purebin_posix::console::writev` without descriptors), then
  `OPENAT` etc. for files.
- **Dynamically linked glibc C:** `purebin_posix::fs::glibc(p, fds,
  files)`: `startup`, `fd::heap` (the loader maps the libraries), `io`,
  the loader's `OPENAT`, `NEWFSTATAT`, `FSTAT`, `FACCESSAT`
  (`/etc/ld.so.preload`), `MPROTECT` (ignored), glibc's `SET_ROBUST_LIST`,
  `RSEQ`, `PRLIMIT64`; then `GETRANDOM` (`programs/hello-glibc`).
- **glibc threads:** the glibc set plus `CLONE3` (`purebin_posix::thread::clone3`),
  `FUTEX`, `EXIT` (→ `purebin_posix::thread::exit_thread`), `GETTID`,
  `RT_SIGACTION`, `RT_SIGPROCMASK`, `MADVISE` (`programs/cpp-threads`).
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
  `UNLINKAT` (`AT_REMOVEDIR`), `CLOSE`, `LSEEK` for `rewinddir`; zig's
  musl `opendir` asks for the CPU count (`SCHED_GETAFFINITY`).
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

## Getting a binary

- C: `zig cc -target aarch64-linux-musl -static -O2 -o out prog.c`, then
  `llvm-objcopy --strip-debug out`: what xtask does for every `user/*.c`
  with no build script (`programs/hello-c`).
  zig's musl mallocs with `mmap` only and asks for the CPU count.
- Rust: a standalone Cargo project in `user/` with its own `[workspace]`,
  `target = "aarch64-unknown-linux-musl"` and `linker = "rust-lld"`
  (`programs/hello-rust/user/`).
- Go: built in the kernel by Go from the Nix store, a tool's run whose
  result is cached across tests (`programs/gostuff`: `go build` with
  `CGO_ENABLED=0`, `-trimpath`; nothing is committed but the source).
- Existing programs: from the Nix store, a pinned store path and its
  closure (`purebin_fetch::nix`: `programs/nix-hello`, `programs/sqlite3`,
  `programs/esbuild`).
- Assembly: `programs/hello-asm/user/build.sh`.
- Binaries aren't committed: xtask builds `bin/` from the source in
  `user/` (a Rust project (`Cargo.toml`) or C files by itself, anything else
  by `user/build.sh`), and `xtask run/trace/test` runs it whenever the
  source changed (a stamp in `bin/`; about 2 s for all of them from
  scratch). They're embedded with `purebin_machine::include_aligned!("../bin/x")`.
  Large is fine: pages are mapped in place, shared and copied on write.
  Other programs come from the Nix store (`purebin_fetch::nix`,
  `purebin_node`), fetched and cached by the kernel. A link in `bin/` to
  another program's binary is committed (`git add -f`: `bin/` is ignored).
- Keep the source and build script in `programs/<name>/user/`, data files
  in `programs/<name>/files/`. Don't stage anything in a new directory
  under `programs/` before `xtask new`: every directory there must be a
  crate, or every cargo command fails.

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

- See `programs/hello-glibc`. A library glibc hasn't shows as "error
  while loading shared libraries" (exit 127): take it from its store
  path too.
- `zig cc -target aarch64-linux-gnu.2.28` builds a binary for an older
  glibc, which runs with any newer one (`programs/hello-glibc`,
  `programs/cpp-threads`). Programs from the Nix store name their loader
  and libraries by store path: only `/nix/store` to mount
  (`programs/nix-hello`, `programs/sqlite3`).
- Reports name the file for addresses in a library
  (`pc 0x200017f770 (libc.so.6+0x9f770) <__ptmalloc_init+0x48>`).

## Several programs, and what connects them

A kernel can run several programs, each with its own address space,
syscall table and descriptors (`k.program` again, its own `Fds`), side by
side as threads on the one CPU. They share only what their handlers
share. Programs whose codes all count are tool runs, merged in one
evaluated graph (`purebin_run::graph::first_failure(&[a, b])`, `merge`).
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
| a long startup, the same for every run (Node loading a build tool) | `tool.snapshot(args)`: a run's arguments read from fd 3; executions continue a copy of the process taken at that read | `programs/snapshot` |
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
