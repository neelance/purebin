# Subsystems and syscall tables per program (design)

Status: design, largely implemented (steps 1-7; see "Migration").
Describes where the file system and file descriptor code should go, and
the longer-term goal it serves: **several programs in one kernel, each
with its own syscall table**, all defined by one harness (the kernel
crate's `src/main.rs`).

Terminology: the *harness* is the kernel definition, the `setup` code. An
earlier draft of this note used "harness" for a program's syscall table;
that's now just its syscall table.

## Goal

- A kernel composes one or more programs. Each program has its own
  syscall table, with its own handlers and shortcuts, as each program
  has its own kernel today.
- Programs are wired together in code: a pipe from one program's stdout
  to another's stdin, a file system both see, a shell a tool may `exec`.
  No configuration language ("Code, not configuration" in `PLAN.md`).
- Every feature beyond the core is a *subsystem* (file descriptors, file
  systems, epoll, pipes, later networking). A kernel that doesn't use one
  doesn't contain it: the linker drops it, and a test checks that.

## What's wrong today

- `Kernel` contains the `FileSystem` (file table, fd table), so every
  kernel carries it as data. `hello-asm`, which only calls `write` and
  `exit_group`, has a 62 KB `KERNEL` static, mostly the file table.
- `sys::ALL` (the ready-made handler list) held a function pointer to
  every handler. Nothing called them; they only checked at compile time
  that each path exists. They pulled every handler into every kernel:
  `hello-asm` contained `openat`, `renameat`, `getdents64`, `epoll_ctl`.
  (Fixed: migration step 1.)
- `Fd` is a closed enum (`Stdin`, `Stdout`, `Stderr`, `File`, `EventFd`,
  `Epoll`), and `fs.rs`'s `read`/`write`/`size` match on every variant: a
  new kind of descriptor (pipe, socket, `/dev/null`) means editing the core.
- Handlers mix the Linux ABI (flags, `struct stat`, errno order) with
  storage: `sys::fs::fstat` only knows the files `fs.rs` stores, and
  changing where one file's bytes come from means replacing `openat`,
  `fstat`, `newfstatat`, `read` and `getdents64` consistently.
- Handlers reach the file system through a global (`ctx.fs()`), so the
  dependency is invisible at the call site.

## Design

### Layers

Each layer may only use the layers above it. The core never names a
subsystem; `fd` never names `fs`.

| Layer | Contains | Uses |
|---|---|---|
| core | boot, MMU, traps, dispatch, ELF loader, threads, UART | — |
| `sys::console` | `write`/`writev` for fds 1 and 2 by number, no table | core |
| `sys::mem` | `brk`, anonymous `mmap`, `mremap` | core |
| `sys::fd` | fd tables with stdio at 0–2; `read`, `write`, `close`, `fstat`, `lseek`, `fcntl`, `dup`; `mmap` of files | core, `mem` |
| `sys::fs` | mounts, path resolution, path syscalls (`openat`, `newfstatat`, `mkdirat`, ...); `ReadOnly`, `Ram`, `Tar` | `fd` |
| `sys::poll` | `eventfd2`, `epoll_*` | `fd`, threads |
| `sys::pipe` (later) | pipes | `fd`, threads |

`fstat` is a descriptor call, so it moves from `sys::fs` to `sys::fd`.
The file-capable `mmap` lives in `fd` and calls `mem`'s anonymous one,
rather than `mem` reaching into the fd table.

### Subsystems are instances; handlers are bound to them

A subsystem is an ordinary value created in `setup`. Its handlers are
methods bound to that instance, and dependencies between subsystems are
passed explicitly:

```rust
let fds = sys::fd::Fds::new();                  // stdin, stdout, stderr at 0-2
let files = sys::fs::Files::new(&fds, root);    // opens files into `fds`
p.syscall(nr::READ, fds.read());
p.syscall(nr::OPENAT, files.openat());
```

- No hidden global state: what a handler depends on is visible where it
  is registered. No "forgot to enable the subsystem" failure mode: using
  a handler *is* using the subsystem.
- If `setup` never creates an `Fds`, nothing references its code and the
  linker drops it.
- Instances can be unit-tested on the host (`cargo test`), without the
  kernel's globals.
- Instances live for the whole run: `new()` returns a `&'static`
  reference (`Box::leak`), with `RefCell`/`Cell` inside (one core,
  handlers never wait, so no locks). A bound handler is a `Copy` closure
  capturing that reference, `move |ctx, args| handlers::read(self, ctx,
  args)`; `p.syscall` stores closures of up to 16 bytes inline, so
  registering needs no heap and closures keep their type inference.

Rejected alternative: each subsystem module as a singleton (state in a
module static, handlers as plain functions). Simpler for one program, but
it hides dependencies and can't give two programs separate namespaces.

**Rule: bind handlers to a subsystem instance, never to one process's
table.** An `Fds` instance is a *namespace family*: it holds the fd tables
of every process that shares it, and each call picks the calling
process's table. `fork` copies the table, threads share it (`clone`
flags decide, as on Linux), and no handler is ever rebound at run time.

### Open files and file systems

Two traits, as in Linux, gVisor and Starnix. Implementations talk in Rust
types (`Metadata`, `DirEntry`, `OpenFlags`, `SeekFrom`); the Linux ABI is
encoded only by the handlers, once.

```rust
pub trait OpenFile {                       // what an fd points to
    fn read(&self, ctx: &mut Ctx, buf: &mut [u8]) -> Result<usize, Errno> { Err(Errno::EBADF) }
    fn write(&self, ctx: &mut Ctx, buf: &[u8]) -> Result<usize, Errno> { Err(Errno::EBADF) }
    fn read_at(&self, buf: &mut [u8], off: u64) -> Result<usize, Errno> { Err(Errno::ESPIPE) }
    fn seek(&self, pos: SeekFrom) -> Result<u64, Errno> { Err(Errno::ESPIPE) }
    fn metadata(&self) -> Metadata;
    fn readiness(&self) -> Option<Readiness> { None }   // None: epoll_ctl says EPERM
    fn read_dir(&self, pos: usize) -> Option<(DirEntry, usize)> { None }
}

pub trait FileSystem {                     // what a mount point holds
    fn lookup(&self, path: &Path) -> Result<NodeId, Errno>;
    fn metadata(&self, node: NodeId) -> Metadata;
    fn open(&self, node: NodeId, flags: OpenFlags) -> Result<Rc<dyn OpenFile>, Errno>;
    fn create(&self, path: &Path) -> Result<NodeId, Errno> { Err(Errno::EROFS) }
    fn unlink(&self, path: &Path) -> Result<(), Errno> { Err(Errno::EROFS) }
    // mkdir, rename, symlink, readlink, ...: defaults EROFS / EINVAL
}
```

- An fd table entry is `{ file: Rc<Open>, cloexec }`; `Open` is the open
  file description: the `OpenFile`, its status flags (access mode,
  `O_APPEND`, `O_NONBLOCK`) and its offset. Two fds (after `dup`, or in
  parent and child after `fork`) share it. File types don't block: they
  return `EAGAIN`, and `Open::or_wait` blocks unless `O_NONBLOCK`. (As
  built; the sketch above is the original plan.)
- `Files` owns the mount table and resolves paths across mounts (`..`,
  symlinks, `EXDEV` for `rename` across mounts, listing a directory that
  holds a mount point). File systems only resolve paths inside themselves.
- An unlinked file stays alive while open because its open file holds an
  `Rc` to it: the `Ram` file system's own business.
- Shared notions, kept explicit: implementations get `ctx` to block
  (`ctx.block(key, ...)`); epoll asks each watched open file for
  `readiness()` (it watches descriptor numbers for now; Linux watches the
  open file, which `Weak` references would model); `mmap` reads through
  `read_at`; `Files` gives each mount a device number and file systems
  number their own nodes, so (`st_dev`, `st_ino`) pairs are unique;
  implementations report limits with `ctx.unsupported(...)`.

### The core's extension points

Some work happens outside any syscall. The core knows subsystems only
through one trait, `kernel::Subsystem`, whose methods all default to
doing nothing; an instance registers itself when it is created
(`register_subsystem`, done by `Files::new`). Implemented (step 4):

- **`file(path)`:** where the ELF loader finds `PT_INTERP`. `Files`
  answers through its mounts. Without one, a dynamically linked program
  panics with a message saying what to add.
- **`summary()`:** extra summary lines (`Files`' "system files looked up
  but not provided").
- **`at_exit()`:** after the summary; `Files` sends its exports
  (`files.export("/out/bundle.js")`).

Later, for several programs: `on_spawn(parent, child, flags)`,
`on_exec`, `on_exit`.

### A syscall table per program

`k.program(...)` returns a handle, and handlers are registered on it:

```rust
let p = k.program(include_bytes!("../bin/hello-glibc"), &["./hello-glibc"]);
p.syscall(nr::READ, fds.read());
```

Several programs, wired in code:

```rust
let fds = sys::fd::Fds::new();
let (r, w) = sys::pipe::new();

let a = k.program(include_bytes!("../bin/lua"), &["lua", "/script.lua"]);
a.fd(1, w);
a.syscall(nr::WRITE, fds.write());
// ...

let b = k.program(include_bytes!("../bin/wc"), &["wc", "-l"]);
b.fd(0, r);
b.fd(1, sys::console::stdout());
b.syscall(nr::READ, fds.read());
// ...

k.exit_with(b);
```

- Which program writes to QEMU's stdout and whose exit ends the kernel
  are explicit (`fd(1, ...)`, `k.exit_with(...)`).
- `exec` only starts binaries the harness registered a program (with its
  syscall table) for (`k.executable("/bin/sh", sh)`); an unknown path
  stops with a report, like an unimplemented syscall. A forked child keeps
  its parent's syscall table until it `exec`s.
- Each program needs its own address space: static non-PIE binaries are
  linked at fixed addresses (`0x1000000` is common). A page table per
  process, `TTBR0` switched with the thread, ASIDs to avoid TLB flushes;
  the kernel's mapping stays shared. Threads belong to a process; the
  cooperative scheduler barely changes.
- Reports (STOP, UNSUPPORTED, faults, the summary) name the program; the
  summary has a block per program.

## Examples

`hello-asm`: no fd subsystem at all.

```rust
fn setup(k: &mut Kernel) {
    let p = k.program(include_bytes!("../bin/hello"), &["hello"]);
    // fd 1 and 2 go straight to the console; other fds are EBADF.
    p.syscall(nr::WRITE, sys::console::write);
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
```

`hello-glibc`: file descriptors and a read-only file system.

```rust
fn setup(k: &mut Kernel) {
    let p = k.program(include_bytes!("../bin/hello-glibc"), &["./hello-glibc", "one", "two words"]);
    p.env(&["GREETING=hi there"]);

    // Files: glibc's loader and libraries, read-only.
    let mut root = sys::fs::ReadOnly::new();
    root.file("/lib/ld-linux-aarch64.so.1", include_bytes!("../bin/lib/ld-linux-aarch64.so.1"));
    root.file("/lib64/libc.so.6", include_bytes!("../bin/lib/libc.so.6"));
    root.file("/lib64/libm.so.6", include_bytes!("../bin/lib/libm.so.6"));
    root.file("/lib64/libdl.so.2", include_bytes!("../bin/lib/libdl.so.2"));
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(&fds, root);
    p.interpreter_from(&files);

    // The dynamic loader: open, read and map each library.
    p.syscall(nr::OPENAT, files.openat());
    p.syscall(nr::FACCESSAT, files.faccessat());
    p.syscall(nr::READ, fds.read());
    p.syscall(nr::FSTAT, fds.fstat());
    p.syscall(nr::CLOSE, fds.close());
    p.syscall(nr::MMAP, fds.mmap()); // anonymous memory and file mappings
    p.syscall(nr::BRK, sys::mem::brk);
    // Shortcut: all pages stay read/write/execute.
    p.syscall(nr::MPROTECT, sys::ignore);
    // Shortcut: memory is never freed.
    p.syscall(nr::MUNMAP, sys::ignore);

    // glibc's startup.
    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::SET_ROBUST_LIST, sys::thread::set_robust_list);
    p.syscall(nr::RSEQ, sys::thread::rseq_unavailable);
    p.syscall(nr::PRLIMIT64, sys::process::prlimit64);
    p.syscall(nr::GETRANDOM, sys::random::getrandom_deterministic);

    p.syscall(nr::WRITE, fds.write());
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
```

A program that writes files and uses a large read-only tree:

```rust
let mut root = sys::fs::Ram::new();
root.file("/data/input.txt", include_bytes!("../files/input.txt"));
let files = sys::fs::Files::new(&fds, root);
files.mount("/usr/lib/node_modules/npm", sys::fs::Tar::new(include_bytes!("../bin/npm.tar")));
files.mount("/dev/null", sys::fs::dev::Null);
```

Mixing `sys::console::write` with `fds.read()` is allowed: `write(1)` then
bypasses the fd table, so a program that `dup2`s over stdout needs
`fds.write()`. The guide should say so.

## Costs and consequences

- **A heap.** `Rc` open files, instances and growable tables need
  `alloc` (done: `heap.rs`, with reuse of freed blocks, since open files
  and buffers come and go).
- **Handlers may carry state** (done): `p.syscall` stores up to 16 bytes
  of a `Copy` closure inline instead of requiring zero-sized handlers. The
  summary shows a bound handler's closure type
  (`sys::fd::Fds::read::{{closure}}`) as `fds.read()`. An earlier attempt
  with a separate `Bound` type and `impl IntoHandler` broke closure type
  inference in every kernel.
- **`sys::ALL` keeps strings only** (`nr`, path, note, and which
  subsystem a handler needs), so it no longer links every handler into
  every kernel. Stop reports still suggest handlers from it; a suggestion
  for a bound handler names the method (`fds.read()`).
- **Every program crate changes:** `k.file` became an explicit file
  system (step 4); `k.syscall` became `p.syscall` (step 6).
- **A checked guarantee:** `xtask test` asserts that `hello-asm`'s kernel
  contains no `purebin::sys::fd` or `purebin::sys::fs` symbols, so the
  property doesn't quietly regress.

## Migration

Each step is useful on its own and keeps all programs passing.

1. **Done:** `sys::ALL` without function pointers (`r!` derives the path
   string from the path and checks it at compile time), and the symbol
   check (`programs/<name>/expected_absent`, used by `hello-asm`). This
   took `hello-asm`'s kernel code from 239 KB to 150 KB (debug build): only
   the registered handlers remain. `purebin::fs` is still linked because
   `Kernel` contains the file table; it joins `hello-asm`'s list in step 4.
2. **Done:** heap allocator (`purebin/src/heap.rs`): size classes 16 B
   to 2 KiB with free lists, larger blocks as pages, freed memory reused.
   Tested by `programs/heap`; `hello-asm` checks it isn't linked.
3. **Done:** `sys::fd` (`Fds`, `OpenFile`, stdio, `dup`/`dup3`/`F_DUPFD`,
   close-on-exec kept per descriptor), eventfd and epoll as open files
   bound to `sys::poll::Poll`, and `sys::console` for programs that only
   print (hello-asm, hello-c, hello-rust, bench, threads, sysinfo use no
   table). So programs change only once, `sys::fs::Files` came in this
   step too, still over the old file table (then `k.file`): the path syscalls
   are already bound to it. `k.stdin` became `fds.stdin`. `dup` behavior
   is checked against Linux in `programs/edgecases`.
4. **Done:** `Files::new(fds, root)` mounts `root` at `/`, `files.mount`
   adds more; path resolution, trailing slashes, `EXDEV` and the
   missing-system-files notes live in `Files`, for every file system. The
   old table is `sys::fs::Ram` (`sys/fs/ram.rs`), growable (no 128-file
   limit). `Kernel` has no file table any more; `k.file`/`k.export` became
   `root.file`/`files.export`; the core's hooks are the `Subsystem` trait.
   `hello-asm`'s `KERNEL` static went from 62 KB to 28 KB. Mounts are
   checked against Linux (a tmpfs at `./mnt`) in `programs/mounts`.
5. **Done:** `sys::fs::ReadOnly` (`sys/fs/read_only.rs`): embedded files
   served in place, a `BTreeMap` from path to node, every change `EROFS`,
   `access(W_OK)` `EROFS` (`FileSystem::read_only`). Checked against a
   read-only tmpfs in `programs/mounts`; `hello-glibc`'s root is one.
   Paths are absolute within the file system, as for `Ram`. Still to come
   for npm: `fs::Tar` (a whole tree from one archive).
6. **Done:** `k.program(...)` returns a `&'static Program` (methods take
   `&self`, so handles can coexist in step 7); its syscall table,
   counters, environment, stack size, `permissive` and process facts
   moved out of `Kernel`, which keeps only the program and the
   subsystems. Dispatch, `ctx.process()` and the summary go through
   `kernel::current_program()` (the one program; with several, each
   thread will record its own). The first program is a static, so
   `hello-asm` still links no heap. `k.syscall`, `k.env`,
   `k.stack_size` and `k.permissive` are gone.
7. **Done:** an address space per program (TTBR0 switched with the
   thread; the kernel's first-GiB table is copied per space because user
   pages share it with the device mappings), threads that belong to a
   program, futex keys scoped to their program (kernel keys like pipes
   are global), program exit (its threads end, its `Fds` closes
   everything), kernel exit when all programs have (with the last one's
   status), `sys::pipe`, per-program labels in reports and the summary,
   and per-program code modules (with several programs, each binary is a
   module, so xtask symbolizes it by name). Extra programs live in page
   allocator frames (initialized in place: a ~30 KB struct overflowed the
   64 KiB kernel stack in debug builds). Tested by `programs/pipeline`
   (`lua | wc`, ~100 KB through a 64 KiB pipe), matching Linux.
   Differences from the plan: each program gets its own `Fds` (no
   namespace families until `fork` needs them), wiring is
   `fds.set(1, w)` rather than `p.fd(1, w)`, the exit code is the last
   program's (no `k.exit_with` yet), and there is no `pipe2` syscall yet.
8. **On hold (2026-11-22):** `fork`/`exec` with registered executables
   (npm's install scripts run `/bin/sh`). Not needed for an offline
   `npm install` without scripts; back on the list when a program starts
   other programs at run time.

## Open questions

- Are stdin, stdout and stderr present by default in a new `Fds`, or does
  each program wire them (`p.fd(1, sys::console::stdout())`)? Explicit is
  clearer for composition; a default is shorter for one program.
- Exit code when several programs run: the last program's for now; is
  a `k.exit_with(p)` needed? Do tests need each program's stdout
  separately?
