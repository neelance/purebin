# Processes: spawn and exec decided by the harness (design)

Status: steps 1 to 4 of the migration are done (`Template`, `Program`,
`Template::spawn`, `sys::spawn`: vfork, fork, exec handler, wait4; real
git clones over HTTPS, `programs/git-clone`). Replaces step 8 of `SUBSYSTEMS.md`
("`fork`/`exec` with registered executables"). First target: real `git`,
which starts helper programs (`git-remote-https`, `git index-pack`);
later npm's install scripts (`sh -c ...`) and build tools that run
compilers.

## Goal

- A program may start other programs, but **what it may start is the
  harness's code**, like its syscall table: `exec` is a request to the
  harness, not a lookup of a binary in a file system.
- The harness decides per request: run it (with which binary and which
  syscall table), refuse it, and later answer it from the action cache
  without running anything.
- The common pattern is supported fully: *spawn* (vfork, `posix_spawn`
  or `fork`, then `execve` soon). `fork` copies the parent's memory at
  once: a big process that forks workers would want copy-on-write.

## Today

Before this design, a `Program` was a process made in `setup`: one
address space, one `Fds`, one syscall table, one pid, one exit status,
in a list frozen after setup (`kernel::Table`). Threads (`clone` with
`CLONE_VM | CLONE_THREAD`) share everything but registers and stack.
`sys::map` needed "the same tool, run again with other arguments" and
used a fixed pool of worker programs restarted with `Program::set_argv`
(steps 1 and 2 below replaced that).

## Design

### Templates and processes

- A **template** is made in `setup` and fixed: a binary (embedded, or
  given later as `Archive::binary_for` does today), an environment, a
  name, and a setup function that gives each process from it its syscall
  table. It's today's `Program` minus the run-time state.
- A **process** is made at run time from a template: an address space,
  threads, a descriptor table, a pid, a parent, an exit status. Processes
  aren't in the frozen tables; they come and go.
- What `setup` starts directly is a process of a template, as today
  (`k.program(...)` stays as the short form: a template plus its first
  process).

```rust
let remote = k.template(remote_https_elf, |p, fds, files| {
    purebin::syscalls!(p, { SOCKET => sockets.socket(), /* ... */ });
});
let git = k.template(git_elf, |p, fds, files| {
    purebin::syscalls!(p, { OPENAT => files.openat(), /* no sockets */ });
});
git.on_exec(|e| match e.name() {     // e.path(), e.argv(), e.env()
    "git-remote-https" => e.run(remote),
    "git" => e.run(git),
    _ => e.refuse(Errno::ENOENT),
});
k.start(git, &["git", "clone", "--depth", "1", url, "/repo"]);
```

### The exec handler

- It belongs to a **template**: who may start what is part of a program's
  permissions, and a child can start only what its own template's handler
  allows. No handler: every `execve` is refused (`EACCES`) and reported.
- It sees the path as the program passed it, argv and the environment,
  and returns one of:
  - **run** a template: the process image is replaced (same pid, same
    descriptors minus `O_CLOEXEC`), the new image gets that template's
    binary and syscall table; argv and environment as given, unless the
    handler changes them;
  - **refuse** with an errno (`ENOENT` makes `execvp` try the next `PATH`
    directory; `EACCES` stops it);
  - later, **cached**: the child's outputs and reads match a stored run
    (as `sys::map` runs are matched): it isn't started, its output files
    appear and its exit status is the stored one. Per-process hermetic
    caching, at the granularity build tools work;
  - later, **emulate**: kernel code plays the program (a `true`, an
    `uname -m`).
- Why exec, and not library loading, is the harness's decision:
  permissions belong to the process, not to the code. Whatever runs in a
  process (its binary, libraries the loader maps from files, code a JIT
  writes) can make only the syscalls its table allows; a library loaded
  from a file the program wrote gains nothing. The kernel couldn't tell
  the loader's `mmap` from the program's anyway (same syscalls, same
  address space), and refusing `PROT_EXEC` would break JITs (V8). exec
  is different: it changes the syscall table, so the harness decides it.
  The new image's binary comes from the template (embedded or downloaded,
  `Archive`), not from a path.
- Libraries matter for hermeticity, not permissions: the loader's reads
  go through the same tracked file systems (a changed library changes a
  cached action's reads), and code mapped from files is named in reports.

### Spawn: vfork, then exec

- `clone` with `CLONE_VM | CLONE_VFORK` (what musl's and glibc's
  `posix_spawn`, Rust's `Command` and `vfork()` do): the child is a new
  process that runs in the **parent's address space**, as a thread does,
  with its own pid and a copy of the descriptor table; the parent waits
  until the child calls `execve` or exits.
- `execve` gives the child its own address space (the ELF loader, as
  `restart` does) from the template the handler chose; the parent goes on.
- A failed `execve` returns to the child (still in the parent's memory),
  which usually writes an error to a pipe and calls `_exit`.
- `fork` (no `CLONE_VM`): an eager copy of the parent's private pages
  (`mmu::copy_space`; pages of embedded binaries stay shared), the parent
  goes on at once. git's `start_command` forks (step 4). Copy-on-write
  would reuse the `SHARED` bit and `mmu::copy_on_write`, plus reference
  counts on frames (a page shared by two processes is freed once both
  are done with it). Not before a program needs it.

### Descriptors, exit status, waiting

- A child starts with a copy of its parent's table: the same open file
  descriptions (`Rc<Open>`: offsets and flags shared, as on Linux).
  `execve` closes `O_CLOEXEC` descriptors. Pipes work across processes
  unchanged (`sys::pipe`).
- The new image's other subsystems (its `Files` root, its sockets) come
  from its template's setup: a child can see other files than its parent
  (git sees the repository; the remote helper needs only sockets). What
  both need, the harness shares by passing the same file systems to both
  setups.
- `wait4`/`waitid`: the parent blocks until a child exits and gets its
  status; an exited child stays until it's reaped. `getppid` gives the
  real parent.
- The kernel's exit code stays what it is today: the last started
  program's. A child's status goes to its parent.

### File system lookups before exec

Programs often look before they exec: `execvp` tries each `PATH`
directory; git looks for `git-remote-https` in its exec path; some
`stat` or `access(X_OK)` first. The handler sees every attempt (with the
full path) and can refuse the wrong directories with `ENOENT`, so plain
`execvp` works without files. For programs that `stat` first, a template
can be shown in file systems (an entry at a path, never readable as the
binary). Which one git needs is to be measured before building.

### What stays out (shortcuts or stubs)

- Signals: still none delivered. `SIGCHLD` isn't needed (programs
  `wait`). `kill` of a child: only "end it" (`SIGKILL`/`SIGTERM`), or
  UNSUPPORTED.
- Process groups, sessions, job control: `setpgid`/`setsid` do nothing.
- Credentials, setuid, per-process rlimits, `/proc/<pid>`, `ptrace`.

## Costs and consequences

- `Program` splits into a template (fixed) and processes (run time).
  Reports (STOP, UNSUPPORTED, faults) name the process (template name and
  pid); the summary stays per template.
- Per-process subsystem instances (a child's `Fds`, its `Files`) are made
  at run time, after the subsystem table is frozen: owned by the process,
  which gives them its hooks (step 2). Still to do: drop them with it
  (today they're leaked).
- The kernel becomes a little bigger only in kernels that spawn: spawn,
  `execve` and `wait4` are bound handlers like the others.

## Migration

1. Done: `Program` split into `Template` (binary, environment, name,
   the summary's counters and handler names) and `Program`, a process
   of a template (argv, its syscall table, pid, address space, exit
   status, held starts): `k.program(...)` makes a template plus one
   process. The name `Program` stays for processes; hooks
   (`program_started`/`program_exited`) get them. The syscall table is
   per process because bound handlers capture the process's own
   instances (`fds.read()`).
2. Done: `Template::spawn(argv, setup)` makes a process at run time
   (`k.template(name, elf)` makes the template in `setup`); subsystem
   instances made inside `setup` (its `Fds`, `Files`) are the process's
   own: its hooks reach them (and the loader's `PT_INTERP` lookup), the
   frozen registry doesn't. `Program::release` after it exited frees its
   address space and reuses its memory and slot. `sys::map` makes a
   process per run (at most `workers` at once) instead of a pool.
   Shortcuts: the released process's subsystem instances are leaked,
   not dropped (they're `&'static`); a kernel whose `setup` makes no
   programs exits with 0.
3. Done: `sys::spawn::Processes`. Templates there have a setup function
   `|p, fds|` that runs per process (at boot, for a `vfork` child with
   the parent's setup, and per `execve` into it), with a descriptor table
   made for the process (`Fds::inherit`: the parent's open files;
   `O_CLOEXEC` ones dropped on exec). `procs.on_exec(template, |e| ...)`
   runs a template or refuses. Core: `Program::fork_vm` (a child in the
   parent's address space; the parent blocks until it execs or exits)
   and `Program::exec` (new template, argv, environment, address space,
   syscall table; same pid). `wait4` reaps (releases) children,
   `getppid`. `programs/spawn`: musl's `posix_spawn` with a pipe on the
   child's stdout, `waitpid`, a refused exec. The harness API differs
   from the sketch above: `procs.template(k, name, elf, |p, fds| ...)`,
   `procs.program(...)` for one started at boot, `procs.on_exec(t, ...)`.
4. Done: real git, `programs/git-clone`: `git clone --depth 1` over
   HTTPS with Alpine's git and 15 more packages (musl, the CA bundle,
   libcurl, OpenSSL and their libraries). Measured: git forks (musl's
   `fork` is `clone(SIGCHLD)`), so `fork` came in (memory copied at
   once). It execs `git remote-https` (→ `git-remote-https`), then `git
   index-pack --stdin` and `git rev-list --objects`, all by path in its
   exec path, after checking them there (`stat`, executable): entries
   made with `Ram::program`. Only the helper's template has sockets. Also
   new: `Archive::binary_for_template`, `Processes::program_later`,
   `Net::want_outbound` (a name resolved at boot for a process made
   later), `pselect6` (curl), and a panic instead of a hang when two
   `Net`s reach the host. Fixed on the way: a thread that blocked and
   was woken before the switch (a packet polled right after its
   handler) lost its restart and returned the handler's 0, which git
   read as end of file (`thread::save_blocked`). Compared with
   `sys::git` (gix), see below.
5. Later: cached exec answers; emulated programs; copy-on-write `fork`
   if a program needs it.

### git or gix for checkouts

| | `sys::git` (gix) | Alpine's git |
|---|---|---|
| Binaries | one static `gix`, embedded (`tools/gix`) | 16 packages, downloaded and cached |
| Processes | one (threads) | git, `git remote-https`, `git-remote-https`, `index-pack`, `rev-list` |
| Network | one table for everything | only the helper has sockets |
| Caching | trees cached by commit; refs resolved | none yet (a cached exec answer would do it) |
| Kernel support | threads, sockets, epoll | also fork/exec, pipes between processes, pselect6 |

`sys::git` stays the library's way to get a checkout (cached, simpler
to use); real git shows that programs which spawn others run unchanged,
and is what a build that calls `git` itself needs.

## Open questions

- Should a refused exec be a STOP (like an unimplemented syscall, to make
  missing handler cases visible) or only a log line? A STOP while
  developing a harness, an errno once it's done, perhaps.
- Is the cached answer keyed by template, argv and environment (and the
  child's reads), and how are its outputs described: the files it wrote,
  as `sys::map` runs see them through their own `/out`?
