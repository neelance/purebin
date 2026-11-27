# Writing a kernel for a program

You have an AArch64 Linux binary (static, or dynamically linked with its
libraries) and want it to run on its own tiny kernel. You don't implement Linux; you implement exactly the syscalls this
binary makes, with whatever shortcuts are safe for it.

The kernel is defined by its **harness**: `programs/<name>/src/main.rs`,
the Rust code (`setup`) that says which programs run, which syscalls each
one may make and how they are answered, which files exist, and how the
programs are wired together. Like an LLM's harness, it decides what the
program can see and do. Everything about a kernel is in its harness
("Code, not configuration" in `PLAN.md`).

## The loop

```bash
cargo xtask new <name> path/to/binary   # scaffolds programs/<name>/
cargo xtask run <name>                  # stops at the first missing syscall
# add the handler it suggests to programs/<name>/src/main.rs, run again, repeat
```

Tip: start `setup` from the closest existing program's `src/main.rs` (C,
Rust, file reading, SQLite...) instead of from empty; it saves several runs.

A stop looks like this:

```
[kernel] STOP: unimplemented syscall mmap#222(0x0, 0x1f000, 0x3, 0x22, -1, 0x0)
[kernel]   at pc 0x1016bc0 <mmap+0xa0>, lr(x30) 0x1016550 <heap.PageAllocator.map+0xbc>
[kernel]   ready-made handler: p.syscall(nr::MMAP, sys::mem::mmap);
```

- `name#number(args)` shows only the syscall's real arguments. Paths and
  `write` buffers are shown in quotes; other pointers are shown as addresses.
- `xtask` adds `<function+offset>` to addresses using the binary's symbol
  table (Rust and C++ names are demangled). `lr` is usually the caller of the libc
  wrapper: it tells you *why* the program makes this call. Keep symbols in
  binaries (strip debug info only).
- **Output may be missing at a stop.** stdout is never a terminal here, so
  libc buffers it: lines the program printed but hadn't flushed yet are lost
  when the kernel stops. That doesn't mean your handlers are wrong. Use
  `cargo xtask trace <name>` to see the actual `write` calls.

### When the program prints an error instead of stopping

A handler that *exists* can still return an error, and the program may
report it in its own words (SQLite: "disk I/O error", a C tool: "Invalid
argument", esbuild: "Could not resolve"). Things to check, in order:

1. `[kernel] UNSUPPORTED: ...` lines on stderr. Ready-made handlers print one
   when the program asks for something they deliberately don't do (e.g. an
   unknown `fcntl` command). The line shows the call and the call site;
   write a custom handler for that case.
2. The syscall summary at exit (below): which syscalls failed, with which
   errnos (`[2 failed: ENOENT]`), and which system files (`/proc/...`,
   `/etc/...`) the program looked up that the kernel doesn't provide. Many
   failures are normal probes (Go reads `/proc/self/cgroup`, SQLite checks
   for a journal file); look for one that fits the error message.
3. Run `cargo xtask trace <name>` (add `--only=openat,newfstatat` to narrow
   it) and look for negative results (`= -2 (ENOENT)`) just before the error
   appears.

When the output is right, record it and run the test:

```bash
# programs/<name>/expected.txt   exact stdout
# programs/<name>/expected_exit  exit code, if not 0
cargo xtask test <name>
```

Optional: `programs/<name>/expected_absent` lists symbol prefixes the
kernel must not contain (one per line, `#` comments), e.g.
`purebin_posix::poll::`. `xtask test` fails if any is linked in. Use it to
pin down that a kernel doesn't carry subsystems it doesn't use (see
`programs/hello-asm`).

`cargo xtask trace <name>` logs every syscall with its result. Use it to
see what the program does before and after a problem. Traces of big
runtimes are long (Go: ~700 calls); `--only=futex,clone,epoll_pwait` keeps
just those syscalls' lines (including their `woken`/`timed out` lines) and
everything that isn't a trace line.

### Checking files the program writes

Files live in the guest's RAM, so the host can't see them, unless the kernel
exports them. Add one line per file to `setup` (`files` is the
`sys::fs::Files` instance, see "Subsystems"):

```rust
files.export("/out/report.txt");
```

At exit the kernel tells the host where each exported file is in memory (as
it is then; "didn't exist" if the program never created it or deleted it),
and xtask copies the bytes straight out of guest RAM through QEMU's control
socket (QMP `pmemsave`). That is fast: a 100 MiB file takes about half a
second, emulated or accelerated.

- `cargo xtask run`/`trace`/`test` save them under
  `target/purebin-files/<name>/` (e.g. `target/purebin-files/files/out/report.txt`).
- `cargo xtask test` compares every file in `programs/<name>/expected_files/`
  with the export at the same path (`expected_files/out/report.txt` ↔
  `/out/report.txt`), byte for byte, and fails on a difference, a missing
  `files.export`, or a file the program didn't create.
- `files.export_tree("/proj/node_modules")` sends every regular file under
  a directory, plus a listing `/proj/node_modules.tree` (one line per entry:
  `d path`, `f path size`, `l path -> target`, sorted). Make the expected
  listing on Linux with the `find` command in `Files::export_tree`'s docs
  (see `programs/npm-install`).
- A kernel with exports doesn't power off by itself: it waits for xtask to
  copy the files and quit QEMU. Run it through `cargo xtask`, not plain QEMU.

### The syscall summary

Every run ends with a summary on stderr: each syscall the program made, how
often, and which handler answered it, i.e. which shortcuts the result
depends on.

```
[kernel] syscall summary: 192 calls of 19 kinds, 22 failed, 0 UNSUPPORTED
[kernel]   fcntl                  43  fds.fcntl() (F_DUPFD, close-on-exec kept, ...)
[kernel]   newfstatat             38  files.newfstatat() (files 0644, ...)  [20 failed: ENOENT]
[kernel]   mprotect               24  sys::ignore (does nothing: all pages stay read/write/execute)
[kernel]   ...
[kernel]   registered but never called: lseek write readv
[kernel]   system files looked up but not provided (add them to a file system if needed): /etc/passwd
```

Each line shows the handler's shortcut note and, if any calls failed, how
many and with which errnos. Use it to write NOTES.md (every handler listed
is a behavior the program relies on), to spot handlers you registered but
this run doesn't need, and to find a kernel limitation behind an error
message (see above). "Never called" doesn't mean "never needed": error
paths or other inputs may use them. The system-files line lists missing
paths under `/proc`, `/sys`, `/dev`, `/etc`, `/run` and `/var` (up to 8);
provide one with `root.file` if the program needs its contents.

## The setup function

The library is split into crates; a kernel depends on the ones it uses,
so its `Cargo.toml` shows what it can do at all (no `purebin-net`, no
network code):

| Crate | What |
|---|---|
| `purebin` | the core: `Kernel`, programs and templates, memory, traps, threads, the syscall table, reports |
| `purebin-posix` | files, descriptors, pipes, poll, memory, processes, threads, time, `spawn`, `rerun` |
| `purebin-net` | TCP between programs; ports from the host, outbound destinations |
| `purebin-host` | host directories over 9P (`host_dir!`), the action cache (`cache`) |
| `purebin-dashboard` | the dashboard program |
| `purebin-dashboard-files` | the file tree program |
| `purebin-fetch` | `download` (files pinned by hash), `nix` (store paths) |
| `purebin-node` | Node and npm from the Nix store (`Node::v22`, `v24`, `v26`); `node.register(p, ...)`: the syscalls Node itself needs (the harness adds the rest); a registry mirror for npm (`npm_registry`) |
| `purebin-git`, `purebin-map` | a repository's tree; a tool per item |

Harnesses write `use purebin_posix as sys;` and then `sys::fd::Fds`,
`sys::process::exit` (as below); the other crates by name
(`purebin_net::Net`). `crates/purebin-all` depends on all of them (for
`cargo doc`) and checks the ready-made handler list
(`crates/purebin/src/ready_list.rs`).

```rust
use purebin::{Errno, Kernel};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/hello"), &["hello"]); // ELF, argv
    p.env(&["HOME=/"]);                                     // optional

    // Subsystems, only if the program needs them (see "Subsystems" below).
    let root = sys::fs::Ram::new();                         // a file system in RAM
    root.file("/data/in.txt", include_bytes!("../files/in.txt"));
    let fds = sys::fd::Fds::new(p);                          // stdin, stdout, stderr
    fds.stdin(include_bytes!("../files/input.txt"));        // optional (or b"...")
    let files = sys::fs::Files::new(fds, root);             // paths; root at /

    purebin::syscalls!(p, {                                 // the syscall table
        OPENAT     => files.openat(),                       // ready-made, bound
        READ       => fds.read(),
        WRITE      => fds.write(),
        EXIT_GROUP => sys::process::exit,                   // ready-made, plain
        MPROTECT   => sys::ignore,                          // shortcut: returns 0
        IOCTL      => |_ctx, _args| Err(Errno::ENOTTY),     // custom closure
        UMASK      => my_umask,                             // custom fn (below)
    });
}

purebin::handler! {
    /// `umask(mask)`: shortcut, every file is 0644 so the mask never matters.
    fn my_umask(_ctx, _mask: u32) -> SysResult {
        Ok(0o022)
    }
}
```

- `k.program(...)` returns the program's handle `p` (a `&'static
  Program`): its syscall table, environment
  (`p.env`), stack size (`p.stack_size`) and `p.permissive()` belong to
  it (precisely: to its `Template`, which the program is a process of;
  see `docs/PROCESSES.md`). A kernel can run several (see "Several programs").
- `nr::*` has every AArch64 syscall number.
- One line per syscall, `nr::` implied. `p.syscall(nr::READ, fds.read())`
  is the same as a `READ => fds.read()` line (stop reports suggest that
  form). To replace a ready-made handler, change the function on its
  line. Registering a syscall twice is a mistake: the kernel panics at
  boot, naming the syscall, the handler already there and your line.
- Helpers that set up a kind of program are plain functions taking `p`
  (`programs/devserver/src/scenario.rs`: `NodeEnv::register` registers
  what every Node program needs; each program adds what's its own).
- Ready-made handlers live in `crates/purebin-posix/src/`; each documents its shortcuts.
- Custom handlers, three forms:
  - **`handler!` (preferred):** declare typed arguments, taken from x0, x1, ...
    in order; trailing ones you don't need can be left out. Types: `u64`,
    `usize`, `i64`, `u32`, `i32`, `FdNum` (a file descriptor; `.raw()` for
    `fds.get(...)`), `UserPtr<T>` (a checked pointer: `.read(ctx)`,
    `.write(ctx, v)`, `.add(n)`, `.is_null()`; for `UserPtr<u8>` also
    `.bytes(ctx, len)`, `.bytes_mut(ctx, len)`, `.cstr(ctx, max)`). See
    `crates/purebin/src/args.rs`, and `crates/purebin-posix/src/` for many examples.
  - A plain `fn(ctx: &mut Ctx, args: [u64; 6]) -> SysResult` (args = x0..x5).
  - A closure `|ctx, args| ...` for one-liners. It may capture up to 16
    bytes of `Copy` data, typically a subsystem instance:
    `move |ctx, args| my_read(fds, ctx, args)` (more is a compile error).
- Return `Ok(value)` or `Err(Errno::...)`; the program sees `-errno`. Named
  constants (`Errno::ENOENT`, `EBADF`, `EINVAL`, `ERANGE`, `ENOSYS`, ...) are
  in `crates/purebin/src/syscall.rs`; for any other, use `Errno(n)` with the Linux number.
- Return values follow the *raw* syscall, not the libc wrapper (e.g. raw
  `getcwd` returns the length including the NUL, not a pointer).
- `Ctx` reads and writes program memory safely: `user_bytes`, `user_bytes_mut`,
  `user_cstr`, `read_user::<T>`, `write_user`. All return `EFAULT` for
  unmapped addresses.
- A custom handler that needs descriptors captures `fds` and uses its
  methods: `fds.get(fd)?` (the open file description, `sys::fd::Open`, or
  `EBADF`, so it also validates an fd), `fds.install(Open::new(file,
  flags), cloexec)`, `fds.remove(fd)`. Your own kind of descriptor (a fake
  device, a generated `/proc` file) is a type that implements
  `sys::fd::OpenFile` (every method has a Linux-like default); `Open`
  handles the access mode, the offset (say `seekable`), `O_APPEND`, and
  blocking: return `EAGAIN` when nothing can be read or written yet, and
  wake `sys::fd::ready_key()` when that changes.
  Custom path handlers capture `files` (`files.lookup(path)` gives the
  file system and node).
  `ctx.process()` has the load address, program break and mmap cursor;
  `ctx.program()` is the program making the call (e.g. to restart it,
  instead of capturing `p`).
- `p.permissive()` makes every missing syscall return `-ENOSYS` (logged)
  instead of stopping. Useful to see how far a program gets; don't ship it.

## Several programs

A kernel can run several programs. Each `k.program(...)` adds one with its
own address space, its own syscall table (give each its own handlers) and
its own process facts; they run side by side as threads on the one CPU.
They share only what their handlers share. For example, a pipe:

```rust
let (r, w) = sys::pipe::new();
let lua = k.program(purebin::include_aligned!("../bin/lua"), &["lua", "/gen.lua"]);
let lua_fds = sys::fd::Fds::new(lua);
lua_fds.set(1, w);                       // lua's stdout writes the pipe
lua.syscall(nr::WRITEV, lua_fds.writev());
// ...
let wc = k.program(purebin::include_aligned!("../bin/wc"), &["wc"]);
let wc_fds = sys::fd::Fds::new(wc);
wc_fds.set(0, r);                        // wc's stdin reads it
wc.syscall(nr::READ, wc_fds.read());
// ...
```

- Give each program its own `sys::fd::Fds` (sharing one panics). When a
  program exits (`exit_group`, or its last thread), its descriptors
  close, so the reader of its pipe sees end of file.
- The kernel exits when every program has exited, with the exit code of
  the last one added (like a shell pipeline's status).
- Pipes: reading an empty pipe blocks (end of file once no writer is
  left), writing a full one (64 KiB) blocks; see `sys::pipe`.
- Futexes are per program (each has its own address space); pipes and
  eventfds work across programs.
- Reports and trace lines start with the program's name (`[wc] STOP: ...`),
  the summary has a block per program, and addresses are shown as
  `0x1014bd0 (wc+0x1014bd0) <read+0x2c>`: xtask looks up the file named
  `wc` under `programs/<name>/` (a link to another program's binary
  works; see `programs/pipeline`).
- A fault in any program still ends the whole kernel.
- `p.restart()` (from a handler, e.g. a custom `exit_group`, as
  `ctx.program().restart()`) starts a
  program again as a fresh process with the same syscall table: its
  threads end, its descriptors close (stdin, stdout and stderr come back;
  pipes don't), its address space and memory are freed. A program whose
  root is a `Ram` sees `root.view()`: a copy of the `Ram` made fresh for
  each run (sharing the bytes), so nothing an earlier run wrote there (a
  cache, temp files) is a hidden input of the next, and nothing a run
  writes reaches the harness's `Ram`. The harness reads what a run
  wrote in `root.view()` until the next run starts (copy what it keeps).
  What a run should pass on is an output the next run starts from
  (`Output::start_from`, below; see `programs/restart`). Mounted file
  systems stay as they are.
- Sockets: `let net = purebin_net::Net::new();` is a network namespace;
  give each program `purebin_net::Sockets::new(net, fds)` and register its
  syscalls: `sockets.register(p)` adds all of them (`socket`, `bind`,
  `listen`, `accept4`, `accept`, `connect`, `getsockname`, `getpeername`,
  `setsockopt`, `getsockopt`, `shutdown`, `sendto`, `recvfrom`), or
  register single ones (`p.syscall(nr::CONNECT, sockets.connect())`).
  Programs in the same `Net` can connect to each other's ports over
  127.0.0.1 (IPv4 TCP only; no TCP/IP underneath: a
  connection is two in-kernel byte streams, read and written like a
  pipe). See `programs/sockets`.
- From the host: `net.reachable_from_host(purebin_net::host_port!(8080))`
  makes port 8080 in that `Net` reachable from the Mac; the program
  listening there accepts host connections like any other. It needs
  vmnet-helper (once: `brew tap nirs/vmnet-helper`, `brew trust
  --formula nirs/vmnet-helper/vmnet-helper`, `brew install
  vmnet-helper`; macOS 26+, no root): the kernel gets its own address on
  a network only the Mac reaches, named after the program while it runs,
  and xtask prints `http://<program>.local:8080/` (and the address,
  `10.77.<n>.2`). Every kernel has its own, so several run side by side
  with the same ports (a second one is `<program>-2.local`). Undeclared ports are refused, and
  nothing goes out that way. `host_port!(7000, "dashboard")` names a
  port in xtask's line. The guest can't connect out to anything unless destinations are
  declared (`outbound!`). A kernel with such a port keeps running until
  QEMU is stopped (see `programs/devserver-host`).
- `p.named("npm")` names a program in reports (default: argv[0]'s file
  name, so two Node programs would both be `[node]`).

### Programs that start programs (`posix_spawn`, `fork`, `execve`)

A program that spawns (`posix_spawn`, `vfork` or `fork`, then `execve`) is made with
`sys::spawn::Processes`: its setup function runs per process, with a
descriptor table made for that process, and `execve` asks the harness:

```rust
let procs = sys::spawn::Processes::new();
let child = procs.template(k, "child", CHILD_ELF, |p, fds| {
    purebin::syscalls!(p, { WRITEV => fds.writev(), EXIT_GROUP => sys::process::exit });
});
let parent = procs.program(k, PARENT_ELF, &["parent"], |p, fds| {
    purebin::syscalls!(p, {
        CLONE => procs.clone(), EXECVE => procs.execve(), WAIT4 => procs.wait4(),
        DUP3 => fds.dup3(), /* ... */
    });
});
procs.on_exec(parent.template(), move |e| match e.path() {
    "/usr/bin/child" => e.run(child),
    _ => e.refuse(Errno::ENOENT),
});
```

- The handler belongs to the template of the program calling `execve`
  (`e.path()`, `e.name()`, `e.argv()`, `e.env()`); no handler refuses
  every exec (`EACCES`). Nothing is looked up in a file system.
- A `vfork` child runs the parent's code (with the parent's setup and a
  copy of its descriptors) until it execs; `O_CLOEXEC` descriptors close
  at exec. A `fork` child gets a copy of the parent's memory, made at
  once (fine for a fork that execs soon, as git's `start_command`).
- Programs that look before they exec (git runs only a helper it finds,
  executable, in its exec path; `execvp` stats `PATH`) need entries:
  `root.program("/usr/libexec/git-core/git-remote-https")` (an empty
  file, mode 0755; never the binary).
- The handler can change the arguments: `e.run_as(t, &["sh", ...])`,
  or `e.script(sh, "sh")` for a script (argv `sh <path> <args>`).
  `e.full_path()` is the path from the root (programs exec relative
  paths: git runs hooks as `.git/hooks/post-commit`).
- A child starts in its parent's working directory; `execve` keeps it.
- Files: give the program and the processes it starts one
  `sys::fs::Namespace` (the root and its mounts, made once), and call
  `ns.files(fds)` in every setup function. They share mounts, snapshots,
  reads and outputs (a child's reads count for a rerun rule or the
  action cache: `ns.get()` is the program's `Files`); each process keeps
  its descriptors and working directory. A template whose processes
  should see other files makes its own `Files::new(fds, root)` (their
  reads then aren't the program's). `programs/child-reads` shows it.
- A binary can be a file in the processes' files, looked up at each
  start (a download: a Nix store path):
  `procs.template_at(k, name, git.file("libexec/git-core/git-remote-http"), ...)`,
  `procs.program_at(k, git.file("bin/git"), argv, ...)`, with
  `p.start_after(git)` (the store is mounted whole: no single value to
  wait for). An `execve` into a template whose binary isn't
  there fails with `ENOENT`.
- `e.interpreter(contents)` reads a file's `#!` line (through the
  harness's file systems) so the handler can run scripts with their
  interpreter's template.
- `programs/spawn` shows it; `programs/git-clone` uses it for real git
  from the Nix store (git, its HTTPS helper, bash for aliases, hooks and
  git's scripts, coreutils, sed, grep); `docs/PROCESSES.md` has the design.

### Outputs and re-runs (the dev-server scenario)

Programs can feed each other through trees and be re-run when what they
read changes (`programs/devserver`):

```rust
let deps = sys::fs::Output::new(sys::fs::Publish::Exit);
npm_files.mount("/app", app);
npm_files.output("/app/node_modules", deps);             // each npm run writes a fresh tree
sys::rerun::when_changed(npm, npm_files);                // what npm read of its inputs
server_files.mount("/app", app);
server_files.mount("/app/node_modules", deps);           // the last published tree; starts at the first publish
sys::rerun::when_changed(server, server_files);          // of /app and node_modules
```

- A mount of something that can change while the kernel runs (a
  `Source`, an output's reader, a host directory) is an input:
  `Files` records what the program saw of it (`files.inputs()`; see
  "What the kernel provides"). What's fixed by the kernel image (embedded
  files, the store, the harness's `Ram`s) isn't recorded: it's part of
  every cache key already. `sys::rerun::when_changed(p, files)` checks those
  reads whenever the CPU is idle (every thread blocked, or programs
  exited; every 100 ms while it stays idle) and restarts `p` if any path
  would look different: a build step runs again when its inputs change,
  a server restarts. Only what was actually read counts: an edit to a
  file nobody read restarts nothing. (What it wrote to its own root last
  run isn't tracked, and isn't there: each run's root is fresh.)
- A run ends with an exit status, its result whatever the status (a
  failing test is a result: the action cache stores it and a hit
  restores it), or the kernel aborts it (`p.abort(why)`) when it can't
  give the run an input it asked for: a mirror's failed fetch, RAM
  running out. An aborted run is no result: nothing is stored or
  published, and rules start it again after 5 s, doubling up to a
  minute. Without a rule, the kernel exits with 104. Code that waits
  for a run matches `p.ended()`: `Ended::Exited(status)` or
  `Ended::Aborted(why)` (a parent's `waitpid` sees an aborted child as
  killed by signal 9). To test what happens when RAM runs out, limit a
  file system: `ram.ram_limit(bytes)` (`programs/aborted-child`).
- An input the harness builds and edits (the devserver test's app) is
  a `sys::fs::Source`: programs can't write it, and `files.mount` gives
  each run one snapshot of it (and of an output's or a map's reader), so a tree
  never changes under a running program. Reads are compared with the
  latest state, so an edit still restarts a rule's program.
  (`files.mount_live` shows the current state instead: for a viewer.)
- `sys::fs::Output::new(Publish::Exit)` and `files.output(path, out)`:
  the program whose `Files` has the output writes a fresh, empty tree
  at `path` each run (visible only to it and the processes it starts);
  when its run exits with 0 that tree is published, and the output,
  mounted by a consumer, shows it from then on (read-only). Only the
  program's own exit ends the run, not a process it started. Consumers
  never see a half-written tree, and since it's an input of theirs,
  they restart only if files
  they read differ in the new snapshot.
- `out.start_from(input)`: each run's tree starts as a copy of `input`'s
  last published tree instead of an empty one: the output of a command
  that changes its input (`git commit` on a repository). The copy shares
  the bytes until written; `input` never changes, so a failed run
  leaves nothing half-changed. `input` may be `out` itself: each run
  continues from the last good one (`programs/git-clone`: one git
  command after another on `/repo`).
- Mounting a value produced at run time (an output, a map's reader, a
  checkout's or a store path's tree) is depending on it: the program
  doesn't start at boot but when it's first there (else a server would
  start against an empty tree). For anything else, `p.start_after(s)`:
  anything implementing `purebin::StartSignal` (`ready()`) can be
  waited for: the
  kernel starts a waiting program, when it's idle, once all its signals
  are ready (any program can wait, the first too: the kernel then idles
  at boot until one starts). `p.start_later()`: code starts it
  (`p.restart()`, e.g. a fetcher run when there's something to fetch).
- Work runs on demand (`docs/DEMAND.md`): every program that produces
  no value is a goal, and what it waits for or mounts is demanded at
  boot. A cached action's program, a map, a checkout or a store path
  acts only when demanded: by a program that mounts its result, or by
  harness code that reads it outside a mount (a test's driver):
  `cached.demand()`, `step.demand()`, `checkout.demand()`. Unused work
  doesn't run, unused store paths aren't fetched (`programs/lazy`).
- With a rerun rule, the kernel keeps running after every program has
  exited (waiting for changes); end it from the harness or stop QEMU.
- Harness code that advances in phases (a test: check, print, edit an
  input, exit) is a driver: `k.when_settled(move || ...)`, called when
  the kernel is settled (no thread can run, no program can start, no
  subsystem has anything to do), whatever order things were registered
  in; true if it did something. `programs/codegen` shows it.
- An action cache on the host reuses outputs across boots:
  `let cache = purebin_host::cache::open(purebin_host::host_cache!());` then, instead of
  a rerun rule, `cache.action("npm-ci", npm, npm_files, deps)` (it
  refuses a program with a `Generated` mount: no key can hold files
  made at each open).
  At boot and whenever what the program read changes, it looks for a
  stored run whose reads still hold: a hit publishes that run's tree and
  the program doesn't run; a miss runs it and stores its output and reads
  once it publishes. xtask shares `target/purebin-cache` (a fresh, empty
  one for each test) and writes the kernel's identity (a hash of the
  kernel image) there, so rebuilding the kernel starts over. Layout and
  rules: `crates/purebin-host/src/cache.rs`.
- Programs usually also want `files.mount("/dev", sys::fs::Dev::new())`
  (`/dev/null`).
- Programs from the Nix binary cache (durable pins, whole closures):
  `downloads.allow(purebin_net::outbound!("cache.nixos.org", 443))`, `let
  nix = purebin_fetch::nix::Nix::new(downloads)` (the downloads' own store, where
  their curl is too), `let c =
  nix.closure("/nix/store/<hash>-hello-2.12.3")` (find the store path
  with `nix eval` or on Hydra), `let p = k.program_at(c.file("bin/hello"),
  argv)` (the binary, looked up in its files at each start; a run whose
  binary isn't there is aborted), `p.start_after(c)`, `files.mount("/nix/store", nix.store())`. The
  binaries name their loader and libraries by store path: nothing else
  to set up. Every narinfo's signature (cache.nixos.org's key) and every
  NAR's hash is checked; both are cached. ELF files in the store are
  page-aligned: binaries and shared libraries are mapped in place, one
  copy shared by every program. `programs/nix-hello` shows it.
- A git repository's tree: with a `Nix` (above), `let git =
  purebin_git::Git::new(k, nix, net, purebin_posix::host_entropy!())`,
  `git.allow(purebin_net::outbound!("github.com", 443))`, then `let src =
  git.checkout(url, rev)`; mount `src.tree()` (the program starts once
  it's here).
  git comes from the Nix store when a checkout needs it. A commit id is
  used as is (cached: no network, no git); a branch or tag is resolved
  on the remote every boot. To give the
  revision when starting the kernel instead of compiling it in:
  `purebin::kernel_arg!("rev", tracked).unwrap_or("main")` and
  `cargo xtask run <program> rev=v1.2`. `programs/git-tree` shows it.
  The tree is a tracked input (one snapshot, read-only): a cached
  action's key holds what it read of it, whichever commit it is
  (`programs/checkout-key`). Kernel arguments are part of every cached
  action's key; `tracked` leaves one out, for a value that reaches
  actions only through tracked inputs (as `rev` here: commits then
  share cached actions).
- A cached action's key: its name, its program's argv and environment,
  the kernel image and the kernel arguments given (but `tracked` ones),
  and its reads of every input (`purebin_host::cache::Key`, which
  `cache.action` and `purebin_map` share). Two programs under one action
  name with different argv don't share runs (`programs/argv-key`).
- A tool run many times over a tree (a code generator per source file):
  `purebin_map::Map::new(cache, "codegen", input, |tree, runs| ...)`, where
  the mapping calls `runs.run(&["gen", path])` per run (arguments only),
  and `step.tool(k, elf, workers, |p, fds, files| { syscalls!(...) })`
  for the tool's syscall table (`setup` runs per run: each run is a
  process of its own, made by `Template::spawn`). Each run sees the input read-only at `/`
  and writes into its own `/out`; other inputs every run reads are given
  with `step.mount(at, fs)` (in the runs' keys; a tool's setup mustn't
  mount inputs itself, `programs/map-mounts`); it is cached on its own (its reads are
  tracked), so a change of one input file reruns only the runs that read
  it. `step.reader()` is the input with every output merged in (a path
  written twice is a conflict: nothing is published); programs that
  mount it start after its first publish. Dependent steps are chained
  Maps.
  `programs/codegen` shows it.
- Downloads, pinned by hash (`purebin_node` gets npm's
  packages this way; Node itself comes from the Nix store, below): `let downloads = purebin_fetch::download::Downloads::new(k, cache, net, purebin_posix::host_entropy!())`
  makes the fetcher (curl from the Nix store, put into the cache by xtask
  before boot, with its own syscall table: its files, the host clock for
  certificate dates, real randomness for TLS);
  `downloads.allow(purebin_net::outbound!("nodejs.org", 443))` lets it reach a
  host. Then `node.npm_registry()` for npm's registry (a mirror of
  registry.npmjs.org's tarballs in a `Net` of its own: give npm sockets
  in it and `--registry` `purebin_node::NPM_REGISTRY`; npm then needs a
  complete lockfile); `downloads.file(url, Hash::Sha256(..))` for a single
  file (a layer of your own: wait until `fetch.done()`, then
  `fetch.take()`). The kernel checks every file's hash and caches it
  (keyed by the hash: rebuilds keep it); what's missing is fetched in one
  parallel run. A cache hit downloads nothing.
- A dashboard shows each rule's last run live (`Rule::last_run`, a
  `sys::run::Run`: state, what started it, terminal output; a cache hit
  shows the stored run), restarts and reads:
  `let dash = purebin_dashboard::serve(k, net);` (a program, port 7000
  in `net`) then `dash.rerun(rule)`; `dash.reachable_from_host()` to open it on the Mac (xtask prints
  where). The page asks for `/api/state` once a second; the program
  reads it from `/state/state.json`, which the kernel makes at each open
  (`sys::fs::Generated`: a way to hand any program the kernel's state as
  files). Files are shown by a program of their own, the file tree:
  `let tree = purebin_dashboard_files::serve(k, net);` (port 7001),
  `tree.show("/node_modules", deps)` (read-only, under its
  `/srv`), `tree.reachable_from_host()`, and `dash.link("Files",
  purebin_dashboard_files::PORT)` puts a link on the dashboard (to the
  page's host at that port: right when the kernel has its own address).
  Its page refreshes itself once a second. See `programs/devserver-host`.
- A harness can act when the kernel is idle itself: implement
  `purebin::Subsystem::idle` and `purebin::register_subsystem` it
  (`programs/devserver`'s editor; registered last, it acts only when no
  rule restarted anything).

## Subsystems

Handlers that need state (open files, file names, epoll instances) belong
to a *subsystem instance*, created in `setup`, and are bound to it: the
instance's methods return the handlers. Dependencies are passed explicitly.

| Instance | Created with | Handlers | Uses |
|---|---|---|---|
| file descriptors | `let fds = sys::fd::Fds::new(p);` | `fds.read()`, `write`, `readv`, `writev`, `pread64`, `pwrite64`, `lseek`, `close`, `dup`, `dup3`, `fcntl`, `fstat`, `ftruncate`, `getdents64`, `fsync`, `mmap` (files too) | — |
| files by path | `let files = sys::fs::Files::new(fds, root);` (`root`: `sys::fs::Ram::new()` or `ReadOnly::new()`) | `files.openat()`, `newfstatat`, `faccessat`, `mkdirat`, `unlinkat`, `renameat`, `truncate`, `fchownat_fchmodat_ignore` | `fds` |
| eventfd, epoll | `let poll = sys::poll::Poll::new(fds);` | `poll.eventfd2()`, `epoll_create1`, `epoll_ctl`, `epoll_pwait` (all three: `poll.register_epoll(p)`), `ppoll`, `pselect6` | `fds` |

- A kernel only contains the subsystems it creates (the linker drops the
  rest). A program that only prints needs none: `sys::console::write` and
  `writev` know fds 1 and 2 by number. Use `fds.write()` instead once the
  program opens files, reads stdin, or redirects fd 1 (`dup2`).
- `fds` starts with stdin (empty unless `fds.stdin(data)`), stdout and
  stderr at 0, 1, 2. Several descriptors can share one open file (after
  `dup`), and with it the offset, as on Linux.
- The ready-made list and stop reports show bound handlers as `fds.read()`
  etc., with the line that creates the instance ("needs: ..."), so name the
  instances `fds`, `files` and `poll`. Design: `docs/SUBSYSTEMS.md`.

## Ready-made handlers

The list of ready-made handlers, each with its shortcut in one line, is
`ALL` in [`crates/purebin/src/ready_list.rs`](../crates/purebin/src/ready_list.rs). Read it when
planning a kernel; it's grouped by topic (the console, file descriptors,
files by path, memory, process and threads, waiting for events, signals and
time). The same note appears in stop reports, under each suggested handler:

```
[kernel]   ready-made handler: p.syscall(nr::WRITE, sys::console::write);
[kernel]     (fd 1 → stdout, fd 2 → stderr, others EBADF; no fd table)
[kernel]   or p.syscall(nr::WRITE, fds.write());
[kernel]     (stdout, stderr, files opened for writing, eventfds)
[kernel]     needs: let fds = sys::fd::Fds::new(p);
```

and next to each handler in the syscall summary. Details are in each
handler's doc comment. One handler can serve several syscalls (`renameat`
for `RENAMEAT` and `RENAMEAT2`, `sys::ignore` for `MUNMAP`, `MPROTECT`,
`MADVISE`, ...).

Typical sets (see `programs/*/src/main.rs`):

- **Static musl C:** `SET_TID_ADDRESS`, `IOCTL`, `WRITEV`, `EXIT_GROUP`, plus
  `BRK`/`MMAP`/`MUNMAP` if it allocates.
- **Dynamically linked glibc C:** the dynamic loader needs `BRK`, `MMAP`,
  `OPENAT`, `READ`, `FSTAT`, `CLOSE`, `FACCESSAT` (`/etc/ld.so.preload`),
  `MPROTECT` and `MUNMAP` (both `sys::ignore`); glibc's startup adds
  `SET_TID_ADDRESS`, `SET_ROBUST_LIST`, `RSEQ`, `PRLIMIT64`, `GETRANDOM`
  (malloc); then `WRITE`, `EXIT_GROUP` (see `programs/hello-glibc`).
- **glibc threads (`std::thread`, `pthread_create`):** the dynamically
  linked glibc set plus `CLONE3` (glibc 2.34+; `sys::thread::clone3`),
  `FUTEX`, `EXIT` (→ `sys::thread::exit_thread`), `GETTID`,
  `RT_SIGACTION`, `RT_SIGPROCMASK`, and `MPROTECT`/`MADVISE` (stack guard
  pages; both `sys::ignore`) (see `programs/cpp-threads`).
- **Node.js (glibc, `--jitless`):** the glibc threads set plus clocks
  (`CLOCK_GETTIME`, `CLOCK_GETRES`, `GETTIMEOFDAY`), identity (`CAPGET` →
  `sys::process::capget_none`, `GET[E]UID`/`GET[E]GID`, `GETPID`,
  `READLINKAT` for `/proc/self/exe`, `GETCWD`, `UNAME`, `SYSINFO`), libuv's
  event loop (`EPOLL_*`, `EVENTFD2`, `PIPE2` → `pipes.pipe2()`,
  `IO_URING_SETUP` → `sys::unavailable`), `PRCTL` (`sys::ignore`), `FCNTL`,
  `IOCTL`, `WRITE` (see `programs/node`).
- **npm (on Node):** the Node set plus `STATX` (`files.statx()`: libuv's
  `stat`), `MKDIRAT`, `PWRITEV`, `RENAMEAT` (Node's compile cache),
  `GETPPID`, `SOCKET` (`sys::no_sockets`: no networking) (see `programs/npm`).
- **npm install:** the npm set plus `GETDENTS64`, `PREAD64` (the cache),
  `NEWFSTATAT`, `SYMLINKAT` (`.bin` links), `FCHMODAT` (ignored), `UMASK`,
  `GETRUSAGE`, `SCHED_GETAFFINITY` (see `programs/npm-install`).
- **Reading files (musl stdio):** `OPENAT`, `READ`, `READV`, `LSEEK`, `CLOSE`.
- **Writing files (musl):** `OPENAT`, `WRITE`, `READ`, `LSEEK`, `CLOSE`,
  plus what the program does to them: `PWRITE64`/`PREAD64`, `FTRUNCATE`,
  `NEWFSTATAT`, `RENAMEAT`, `UNLINKAT`; stdio's `fopen("a")` adds `FCNTL`
  (see `programs/files`).
- **SQLite-style database (read-only file):** C set plus `OPENAT`,
  `FACCESSAT`, `FSTAT`, `NEWFSTATAT`, `FCNTL` (locks), `PREAD64`, `READ`,
  `READV`, `LSEEK`, `CLOSE`, `GETPID`, `GETUID`, `GETEUID`, `CLOCK_GETTIME`,
  `RT_SIGACTION`, `RT_SIGPROCMASK` (see `programs/sqlite3`). Writing a
  database adds `PWRITE64`, `FSYNC`, `UNLINKAT` (the journal), `FCHOWN` and
  `MREMAP` (see `programs/sqlite3-rw`).
- **Directories** (listing, `mkdir`): `OPENAT` (opens directories
  read-only), `GETDENTS64`, `NEWFSTATAT`, `MKDIRAT`, `UNLINKAT`
  (`AT_REMOVEDIR`); `CLOSE`, plus `LSEEK` for `rewinddir`. zig's musl
  `opendir` mallocs, which asks for the CPU count (`SCHED_GETAFFINITY`)
  (see `programs/edgecases`).
- **System identity:** `UNAME`, `GETCWD`, `GETPID`, `GETUID`/`GETGID`;
  `localtime` also needs `OPENAT` (see Time below).
- **Rust std (musl):** `SET_TID_ADDRESS`, `PPOLL`, `RT_SIGACTION`,
  `RT_SIGPROCMASK`, `SIGALTSTACK`, `BRK`, `MMAP`, `MUNMAP`, `MPROTECT`,
  `WRITE`, `EXIT_GROUP`; `GETRANDOM` for HashMap, `CLOCK_GETTIME` for
  `Instant`, `GETTID` if it panics. Reading files adds `OPENAT`, `FCNTL`
  (musl's `open` sets `FD_CLOEXEC`), `FSTAT` (`fs::read` size hint),
  `NEWFSTATAT` (`fs::metadata`), `READ`, `CLOSE`.
- **Threads (musl pthreads):** C set plus `MMAP`, `MPROTECT` (guard page),
  `MUNMAP`, `RT_SIGPROCMASK`, `CLONE`, `FUTEX`, `EXIT` (→
  `sys::thread::exit_thread`, not `sys::process::exit`), plus `NANOSLEEP`/
  `SCHED_YIELD` if the program sleeps or yields (see `programs/threads`).
- **Go (static, `CGO_ENABLED=0`):** `SCHED_GETAFFINITY`, `OPENAT`, `READ`,
  `CLOSE`, `FCNTL`, `PRLIMIT64`, `MMAP`, `MUNMAP`, `MADVISE`, `PRCTL` (both
  `sys::ignore`), `RT_SIGACTION`, `RT_SIGPROCMASK`, `SIGALTSTACK`, `CLONE`,
  `GETTID`, `FUTEX`, `NANOSLEEP`, `CLOCK_GETTIME`, `WRITE`, `EXIT_GROUP`;
  timers (`time.Sleep`, `time.After`) add `EPOLL_CREATE1`, `EVENTFD2`,
  `EPOLL_CTL`, `EPOLL_PWAIT`; under contention or preemption also
  `SCHED_YIELD`, `TGKILL`, `GETPID`, `EXIT` (see `programs/gostuff`).
  Go's `os` package registers every opened fd with epoll (`EPOLL_CTL`
  gives files and directories `EPERM`, as Linux, and Go falls back to
  plain reads), `os.ReadDir`/`Readdirnames` add `GETDENTS64`, `os.Lstat`
  is `NEWFSTATAT` with `AT_SYMLINK_NOFOLLOW`, `os.MkdirAll` is
  `NEWFSTATAT` + `MKDIRAT`, and `os.Getwd` is `GETCWD` when `PWD` is unset
  (see `programs/esbuild`: a bundler that resolves imports by listing
  directories).
  The trace starts with ~190 `mmap`/`prctl`/`munmap` calls: Go tries 64
  address hints above our 39-bit address space, sees each ignored, and
  falls back. Harmless.

If a handler would be useful to other programs, add it to the library:

1. a documented `pub fn` in `crates/purebin-posix/src/`, written with `handler!` like
   the existing ones (say what shortcut it takes),
2. an `r!(nr::..., module::handler, "note")` entry in the `ALL` list in
   `crates/purebin/src/ready_list.rs` with a one-line note on its
   shortcut, so stop reports suggest it (and a line in the typical sets
   below, if it belongs to one),
4. for cases it deliberately doesn't handle (a kernel limitation, not a
   program mistake): `return Err(ctx.unsupported(Errno::EINVAL, format_args!("...")))`,
   so the refusal shows up as an `UNSUPPORTED` line instead of a silent error.

## Getting a binary

- C: `zig cc -target aarch64-linux-musl -static -O2 -o out prog.c`, then
  `llvm-objcopy --strip-debug out` (see `programs/hello-c/user/build.sh`).
  Note: zig's musl uses Zig's allocator for malloc (mmap only, asks for CPU count).
- Rust: a standalone Cargo project in `user/` with its own `[workspace]`,
  `target = "aarch64-unknown-linux-musl"` and `linker = "rust-lld"` in
  `user/.cargo/config.toml` (see `programs/hello-rust/user/`).
- Assembly: see `programs/hello-asm/user/build.sh`.
- Existing C projects: see `programs/lua/user/build.sh` (download with a
  pinned SHA-256, build with zig).
- Go: `CGO_ENABLED=0 GOOS=linux GOARCH=arm64 go build -trimpath -ldflags=-w`
  (see `programs/esbuild/user/build.sh`).
  `-ldflags=-w` drops the DWARF debug info but keeps the symbols.
- Dynamically linked binaries work too, with their libraries: see the next
  section.
- Binaries are committed with the program and embedded with
  `purebin::include_aligned!` (`include_bytes!`, page-aligned). Strip debug
  info but keep symbols: crash reports and stop reports use them. Large is
  fine (esbuild is 11 MiB): their pages are mapped in place, shared and
  copy-on-write, so a binary takes RAM once (in the kernel image), plus
  the pages the program writes. Use `include_aligned!` for shared
  libraries in a `ReadOnly` file system too: `mmap` maps them in place.
  (With plain `include_bytes!`, everything is copied, which also works.)
- A binary too big to commit (Node: 150 MB) is downloaded by the kernel
  instead: `purebin_fetch::download` with a pinned SHA-256, fetched by a restricted
  program, cached (Node itself now comes from the Nix store: `purebin_node`). Tests share the
  download: `xtask test` fills each test's fresh cache with the
  content-addressed part of `target/purebin-cache`. Such a test needs the
  internet on its first run only.
- Keep the source and build script in `programs/<name>/user/`; data files
  the program reads go in `programs/<name>/files/`.
- Don't stage anything in a new directory under `programs/` before
  `xtask new`: every directory there must be a crate, or all cargo commands
  fail with "failed to load manifest for workspace member".

## Choosing a shortcut

Prefer the smallest behavior that keeps *this* program correct:

- A syscall whose result the program ignores: return `Ok(0)`.
- A query with a fixed answer (uid, terminal size, clock): return a constant.
- Something the program can live without (signals, `madvise`): `Ok(0)`, or an
  error the program handles (check with `trace`).
- Anything the output depends on: implement it properly.

Write every shortcut down in `programs/<name>/NOTES.md`, so a later change
to the binary doesn't silently break an assumption.

## Exit codes

| Code | Meaning |
|---|---|
| program's own | the program called `exit`/`exit_group` |
| 101 | kernel panic or kernel fault (bug in the kernel or a handler) |
| 102 | STOP: unimplemented syscall |
| 103 | DEADLOCK: every thread is blocked without a timeout (see Threads) |
| 132 / 133 / 135 / 139 | program crashed: illegal instruction / BRK / bus error / segfault (like a shell's 128 + signal) |

A crash prints the decoded fault (e.g. "data abort (write), translation fault
at level 2 (address not mapped)"), the fault address, pc (with function name),
sp and all registers. To see the instructions:
`llvm-objdump -d --start-address=<pc> bin/<file>` (llvm-objdump ships in
`$(rustc --print sysroot)/lib/rustlib/<host>/bin/`).

## Dynamically linked programs

A binary with a `PT_INTERP` (`file` says "dynamically linked, interpreter
/lib/ld-linux-aarch64.so.1") runs like on Linux: the kernel loads the
program and the dynamic loader it names, and starts in the loader, which
opens and maps the shared libraries itself (`openat`, `read`, `mmap` of the
file). So the loader and every library are just files in the file system,
at the paths a real system has them:

```rust
let root = sys::fs::ReadOnly::new(); // or Ram, if the program writes files
root.file("/lib/ld-linux-aarch64.so.1", purebin::include_aligned!("../bin/lib/ld-linux-aarch64.so.1"));
root.file("/lib64/libc.so.6", purebin::include_aligned!("../bin/lib/libc.so.6"));
let fds = sys::fd::Fds::new(p);
let files = sys::fs::Files::new(fds, root); // also how the kernel finds the loader
```

- `xtask new` writes these lines (commented out) for the loader and the
  program's direct dependencies (`DT_NEEDED`). Libraries can need more
  libraries (`libstdc++.so.6` needs `libm.so.6` and `libgcc_s.so.1`): when
  one is missing, the loader looks for it with `newfstatat`/`openat` on
  the library directories, and prints "error while loading shared
  libraries: ...: cannot open shared object file" to stderr (exit 127).
- Copy the loader and libraries from one arm64 Linux system, all from the
  same glibc: `podman machine ssh 'cat /lib64/libc.so.6' > bin/lib/libc.so.6`
  (Fedora; the loader looks in `/lib64` without an `/etc/ld.so.cache`.
  Debian uses `/lib/aarch64-linux-gnu`.) A binary built against an older
  glibc runs with a newer one: `zig cc -target aarch64-linux-gnu.2.28`
  builds one (see `programs/hello-glibc/user/build.sh`).
- Reports name the file for addresses in the loader or a library:
  `pc 0x200017f770 (libc.so.6+0x9f770) <__ptmalloc_init+0x48>`. xtask
  finds the function in the file of that name under `programs/<name>/`,
  from its dynamic symbols if it has no others.
- Library mappings are copies of the file's bytes (`sys::mem::mmap`), so
  each library costs its size in RAM again; the embedded file is not
  shared. `/etc/ld.so.cache` and `/etc/ld.so.preload` show up as missing
  system files in the summary; the loader works without them.

## What the kernel provides

- The ELF's `PT_LOAD` segments mapped and copied in (position-independent
  executables load at `0x10_0000_0000`). For a dynamically linked program
  also its dynamic loader (`PT_INTERP`, from the file system), at
  `0x18_0000_0000`; see "Dynamically linked programs". Shortcut: all pages
  are RWX.
- An 8 MiB stack at the top of the 39-bit address space (`p.stack_size(..)`),
  with argc/argv/envp/auxv as Linux lays them out. Shortcut: `AT_RANDOM` is
  fixed, so runs are reproducible.
- `ctx.process()` has the load bias, entry, end of the image (the initial
  program break) and the stack bottom.
- Files: `sys::fs::Ram` is a file system in kernel RAM. `root.file(path,
  data)` adds a file with initial contents (copied to RAM on its first
  write); programs can create, write, truncate, rename and unlink files,
  and create, list (`getdents64`) and remove directories. Parent
  directories are created on demand: `root.file`, creating a file and
  `mkdir` make any that are missing (`/tmp/x` works without a `mkdir /tmp`;
  Linux would say `ENOENT`), so the directories of your `root.file` paths
  exist and list their files (programs creating files or directories get
  `ENOENT` for a missing parent, as on Linux). `/` always exists, and relative paths
  resolve against it. Listings are in creation order (Linux: hash order)
  and start with `.` and `..`. Symbolic links work in both `Ram` and
  `ReadOnly` (`root.symlink(path, target)` in setup; `symlinkat`,
  `readlinkat`, `lstat`, `O_NOFOLLOW` for programs): `Files` resolves
  paths one component at a time, following links across mounts, as Linux
  does (`programs/links`). Creating a file or directory under a missing
  parent is `ENOENT`, as on Linux; give a program the directories it
  expects with `root.dir("/out")`. More file systems can be mounted:
  `files.mount("/mnt", sys::fs::Ram::new())` (renames across mounts are
  `EXDEV`, as on Linux; see `programs/mounts`). `sys::fs::ReadOnly` serves
  embedded files in place (no copy into RAM); every change is `EROFS`,
  files are 0444 and directories 0555. Use it for data the program only
  reads, as root or mounted (e.g. a library directory).
  `sys::fs::ReadOnly::from_tar(include_bytes!("../files/tree.tar"))` builds
  one from a tar archive (ustar, pax and GNU long names, links): a whole
  tree in one line (`programs/npm` mounts npm's ~2,000 files this way).
  Make the archive from the directory to mount: `tar -C dir -cf tree.tar .`
  (on macOS add `--no-xattrs --no-mac-metadata`). A directory on the host:
  `files.mount("/app", purebin_host::Host::new(purebin_host::host_dir!("../app")))`
  (path relative to the source file, as for `include_bytes!`) is read
  live over 9P, read-only; xtask finds the declaration in the kernel
  image and shares the directory with QEMU, so `xtask run`/`test` are
  the way to start such a kernel. Times are 2026-01-01 and owners root,
  listings sorted by name (`programs/hostfs`). To know when what a program read
  has changed, its `Files` records its reads from such an input
  (`files.inputs()`: paths found and missed, content hashes of opened
  files and listings, stats, links); `reads.changed()` names the first path that
  would look different now (`programs/reads`). Shortcuts: memory is never
  freed, every file is 0644 and every directory 0755, all root's,
  directories can't be renamed (UNSUPPORTED), and file contents share the
  RAM (running out gives `ENOSPC` with an UNSUPPORTED line).
  `fds.stdin(data)` is what fd 0 reads.
  For custom behavior (e.g. a fake `/proc` file), write an `OpenFile` and
  a custom `openat` that installs it (see "The setup function").
- Files the program writes stay in guest RAM; `files.export(path)` copies one
  to the host at exit (see "Checking files the program writes").
- Time: the wall clock is 2026-01-01 00:00:00 UTC plus uptime
  (`sys::time::clock_gettime`), so a program that prints the date or time to
  the minute gives the same output every run. There is no time zone: musl
  reads `TZ`, then opens `/etc/localtime`; with neither (`openat` → `ENOENT`),
  local time is UTC. Set `p.env(&["TZ=..."])` if the program needs another zone.
- The loaded image: pages of a page-aligned binary (`include_aligned!`)
  that hold only file bytes are mapped to the embedded bytes, read-only
  and marked shared; the first write to one (by the program or by a
  handler through `Ctx::user_bytes_mut`) gives it a private copy. The
  same for `fds.mmap()` of embedded files (`ReadOnly`, or `Ram` files not
  written yet). The summary's `memory:` line counts shared pages and
  copies.
- All other program memory is demand-zero: the stack, the
  program break (its whole 64 MiB range) and anonymous `mmap` only reserve
  address space, and a page gets RAM when first touched (by the program, or
  by a handler through `Ctx::user_bytes`). Go reserves ~600 MiB of address
  space at startup; this makes that free. Running out of RAM shows up as a
  kernel panic at the touching access ("out of physical memory"), not as
  `ENOMEM` from `brk`; an `mmap` larger than the free RAM still gets `ENOMEM`.
- Single core, no interrupts. 1 GiB RAM (the kernel image included), never
  freed. Threads: see below.

## Threads

Programs that call `clone` (Go's runtime always does, pthreads programs
when they create a thread) get real threads on the one CPU, from the
library (`crates/purebin/src/thread.rs`, handlers in `sys::thread` and `sys::poll`):

- **Preemptive, round-robin.** A thread runs until it blocks (`futex`
  wait, `nanosleep`, `epoll_pwait`), yields (`sched_yield`) or exits, or
  until it has run for 10 ms while another thread is runnable
  (`thread::SLICE_NS`): then it gives way at its next syscall or at the
  timer's interrupt, whichever comes first. A sleeping thread's deadline
  also interrupts a computing one. So a thread that spins in user space
  waiting for another works (`programs/spin`), and so do V8's compiler
  threads. Only programs are interrupted, never kernel code.
- Each thread keeps its own registers, FP/SIMD registers and `TPIDR_EL0`
  (TLS). Thread ids: main thread 1 (= pid), then 2, 3, ...; at most 32 alive.
- When every thread is blocked, the CPU waits for the earliest timeout. If no
  thread has a timeout, the kernel prints `DEADLOCK` with each thread's wait
  (syscall, key, pc, lr) and exits with 103.
- `trace` prefixes lines with the thread (`[t2] futex#98(...) blocks`) and
  logs when a blocked thread continues (`[t2] futex woken = 0x0`,
  `nanosleep timed out = 0x0`).
- Signals are still never delivered (see `tgkill_drop_sigurg`).

### Blocking in your own handler

A handler never waits itself. It asks to be blocked after it returns:

```rust
use purebin::thread::{self, OnWake};

// Sleep until thread::wake(key, n) or the deadline (ns since boot,
// sys::time::uptime_ns()). Other threads run meanwhile.
ctx.block(key, Some(deadline), OnWake::Return(0)); // woken: syscall returns 0
return Err(Errno::ETIMEDOUT);                       // timed out: this result

ctx.block(key, None, OnWake::Restart); // woken: the syscall runs again from scratch
                                      // (if it blocks again, the first deadline still holds)
thread::wake(key, 1);                 // in another handler: wake one waiter (FIFO)
ctx.yield_now();                      // let other threads run first
ctx.tid();                            // calling thread's id
```

Keys are `u64`s: a futex uses its user address; kernel objects use the
address of something in the kernel (never a user address), e.g.
`fs::ready_key()`, which every eventfd write wakes and `epoll_pwait` waits on.

## How the kernel works (for library changes)

Enough to change the library itself, e.g. to add a kernel feature:

- **One kernel stack, used only inside traps.** After boot, the kernel runs
  only when the program traps (syscall, fault). `trap.rs` saves the
  program's general registers, `sp`, `pc` and `pstate` in a `TrapFrame` on
  that stack, calls Rust, and restores the frame on return. Between traps
  the kernel stack is empty, and nothing in the kernel waits.
- **FP/SIMD registers are not saved by traps.** The kernel is soft-float, so
  they keep the program's values through every trap. Only thread switches
  save and restore them (`thread.rs`).
- **Syscalls:** `syscall::dispatch` looks up the handler by number, calls it
  with a `Ctx` (which wraps the frame) and the six argument registers, logs
  it if tracing, writes the result to `x0`, then calls
  `thread::schedule_if_needed`, which may swap the frame for another
  thread's. So a handler's result must be known when it returns; to wait,
  it calls `ctx.block(...)` (see Threads).
- **Faults from the program:** a translation fault in a demand-zero region
  maps a page and retries (`mmu::fault_in`); anything else is reported and
  ends the kernel. Kernel faults and panics exit with 101.
- **Memory:** an address space (TTBR0 table) per program, each also holding
  the kernel's identity map of RAM; a thread switch to another program
  switches TTBR0 (`mmu::switch_space`, no ASIDs: the TLB is flushed). Physical frames come from a bump pointer
  plus free lists of single frames and contiguous runs (`mmu.rs`): freed
  when a program restarts (`mmu::free_space`) and when a `Ram` file's
  buffer is dropped or replaced. The kernel reads program memory directly
  through user addresses after checking them (`Ctx::user_bytes`, which also
  faults in demand-zero pages).
- **Descriptors:** `purebin-posix/src/fd.rs`: `Fds` is a table of `Rc<Open>` (open
  file descriptions: an `OpenFile` with status flags and offset, plus
  close-on-exec per descriptor); stdio is there, pipes and the byte
  channel sockets share in `purebin-posix/src/pipe.rs`, eventfd/epoll in `purebin-posix/src/poll.rs`,
  in-memory files in `purebin-posix/src/fs/ram.rs` (`RamFile`). Subsystem instances live
  for the whole run (`Box::leak`); bound handlers are closures capturing
  them, stored inline by `p.syscall` (at most 16 bytes, no heap). A
  handler written `fn read(this: &Fds, ctx, ...)` in `handler!` gets its
  bound method (`fds.read()`) from the macro.
- **Files:** `purebin-posix/src/fs.rs`: `Files` is the mount table; it normalizes a
  path, picks the file system mounted at its longest prefix, and applies
  what is the same everywhere (trailing slashes, `EXDEV`, the
  missing-system-files notes). A file system implements `FileSystem`
  (lookup, stat, open, and create/remove/rename if writable). The core
  knows subsystems only through `kernel::Subsystem` (the loader's
  `PT_INTERP` file, summary lines, exports at exit). `purebin-posix/src/fs/ram.rs`: `Ram` has one table of entries (files and directories, each
  with its normalized path, no leading `/`; slot 0 is `/`). There is no
  tree: a directory's entries are the table slots whose path's parent is
  the directory's path, and `lookup` compares whole paths. An open file is
  a `RamFile` (entry index, offset, access); for a directory the offset is
  the listing position (`Table::read_dir`).
- **State:** the `Kernel` built by `setup` (handlers, process info)
  plus the subsystem instances it creates and a few module statics (thread
  table, demand-zero regions). Single core and no interrupts, so nothing runs concurrently.
- **Kernel heap:** library and handler code may use `alloc` (`Box`, `Rc`,
  `Vec`, `String`; `extern crate alloc;`). `heap.rs`: size classes from 16
  bytes to 2 KiB with free lists, larger blocks as pages, reused after
  free; `heap::stats()` says how much is in use. Nothing in the core
  allocates, so a kernel that doesn't use the heap doesn't link it
  (`programs/hello-asm/expected_absent` checks that); keep it that way.
- **Exit:** `purebin::exit` prints the summary, announces exported files,
  writes the exit marker to the second UART and powers off (`console.rs`).


## Output channels

- Program fd 1 → QEMU stdout (what `test` compares).
- Program fd 2 and `[kernel]` lines → QEMU stderr.
- `run`, `trace` and `test` use the Mac's hypervisor where there is one
  (Apple Silicon); add `--emulate` to emulate the CPU instead (slower,
  but with instruction tracing; same results).
