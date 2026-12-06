//! Programs that start programs: `posix_spawn` (`clone` with `CLONE_VM |
//! CLONE_VFORK`, then `execve`) and `wait4`, with **exec decided by the
//! harness**: `execve` doesn't look a binary up in a file system, it asks
//! the calling process's program's exec handler, which runs a program,
//! or refuses. What a program may start is the harness's code, like its
//! syscall table.
//!
//! ```ignore
//! let procs = purebin_posix::spawn::Processes::new();
//! let child = procs.program(k, "child", CHILD_ELF, |p, fds, files| {
//!     purebin_machine::syscalls!(p, { OPENAT => files.openat(), WRITE => fds.write(), EXIT_GROUP => purebin_posix::process::exit });
//! });
//! let parent = k.process(PARENT_ELF, &["parent"]);
//! let files = procs.process(parent, root, |p, fds, files| {
//!     purebin_machine::syscalls!(p, {
//!         CLONE => procs.clone(), EXECVE => procs.execve(), WAIT4 => procs.wait4(),
//!         READ => fds.read(), OPENAT => files.openat(), /* ... */
//!     });
//! });
//! files.mount("/src", src); // what every process it starts sees too
//! procs.on_exec(parent.program(), move |e| match e.name() {
//!     "child" => e.run(child),
//!     _ => e.refuse(Errno::ENOENT),
//! });
//! k.exit_code(parent);
//! ```
//!
//! - **The setup function** of a program gives each of its processes its
//!   syscall table, bound to a descriptor table made for that process
//!   (`fds`) and to its files; subsystem instances it makes are the
//!   process's own. It runs for a program in `setup`, for a `vfork` child (with the
//!   parent's setup, as the child runs the parent's code until it execs)
//!   and for every `execve` into the program.
//! - **Files**: a child's are its parent's, shared (the same mounts and
//!   layer; its reads count as the program's: [`Files::share`]), as
//!   on Linux; `execve` keeps them. The first process's are made with it
//!   ([`Processes::process`]), or are a tool's execution's
//!   ([`Processes::started`]).
//! - **Descriptors**: a child's table is a copy of its parent's (the same
//!   open files: offsets shared); `execve` drops the `O_CLOEXEC` ones.
//! - **The working directory**: a child starts in its parent's, an
//!   `execve` keeps it (the kernel's: [`Process::cwd`]).
//! - **The exec handler** belongs to the program of the process calling
//!   `execve`: who may start what is part of a program's permissions. It
//!   sees the path as given, argv and the environment. Without one, every
//!   `execve` is refused (`EACCES`). Each decision is logged.
//! - **`wait4`** waits for a child to exit and reaps it (its process is
//!   released). `getppid` gives the parent's pid.
//!
//! - **`fork`** (`clone` without `CLONE_VM`) copies the caller's memory
//!   at once (no copy-on-write between processes): fine for a fork that
//!   execs soon (git's `start_command`), costly for a big process.
//!
//! **Why exec, and not library loading, is the harness's decision**:
//! permissions belong to the process, not to the code. Whatever runs in a
//! process (its binary, libraries the loader maps from files, code a JIT
//! writes) can make only the syscalls its table allows, so a library
//! loaded from a file the program wrote gains nothing. The kernel couldn't
//! tell the loader's `mmap` from the program's anyway, and refusing
//! `PROT_EXEC` would break JITs (V8). exec changes the syscall table, so
//! the harness decides it, and the new image's binary comes from the
//! program (embedded, or at a path the harness fixed, such as a store
//! path), not from the path the program gives. Libraries matter for
//! hermeticity instead: the loader's reads go through the same tracked
//! file systems, so a changed library changes the program's reads.
//!
//! **Looking before exec**: `execvp` tries each `PATH` directory; the
//! handler sees every attempt (with the full path, [`Exec::full_path`])
//! and refuses the wrong ones with `ENOENT`, so plain `execvp` needs no
//! files. For programs that `stat` or `access(X_OK)` first (git looks in
//! its exec path), an empty file (every file is executable) shows a path
//! as one: what an `execve` of it runs is still the exec handler's
//! decision.
//!
//! A child's end raises `SIGCHLD` in its parent (run by a handler the
//! parent keeps with [`signal::rt_sigaction`](crate::signal::rt_sigaction),
//! else nothing); `kill` ends a child.
//!
//! Shortcuts: a child's exit signal is always `SIGCHLD`; `kill` takes
//! no other process; `wait4`'s rusage is zeroed; children whose
//! parent exited stay unreaped. Process groups and sessions are stubs
//! (`setpgid`/`setsid` do nothing); no credentials, setuid, per-process
//! rlimits, `/proc/<pid>` or `ptrace`.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use purebin_machine::syscall::{Ctx, Errno};
use purebin_machine::thread::OnWake;
use purebin_machine::{Ended, Kernel, Process, Program, Subsystem, UserPtr, handler};

use crate::fd::Fds;
use crate::fs::{Files, Mounted};

type Setup = Rc<dyn Fn(&'static Process, &'static Fds, &'static Files)>;
type OnExec = Rc<dyn Fn(&Exec) -> Decision>;

/// An `execve` the harness decides (see the [module docs](self)).
pub struct Exec {
    path: String,
    /// `path` from the root (a relative one joined to the working directory).
    full: String,
    argv: Vec<String>,
    envp: Vec<String>,
}

/// What the exec handler decided.
pub enum Decision {
    /// Replace the image with a process of this program.
    Run(&'static Program),
    /// The same, with these arguments instead (`argv[0]` included).
    RunAs(&'static Program, Vec<String>),
    /// `execve` fails with this errno (`ENOENT` makes `execvp` try the
    /// next `PATH` directory).
    Refuse(Errno),
}

impl Exec {
    /// The path as the program gave it.
    pub fn path(&self) -> &str {
        &self.path
    }
    /// The path from the root: a relative path (git runs hooks as
    /// `.git/hooks/post-commit`) joined to the working directory.
    pub fn full_path(&self) -> &str {
        &self.full
    }
    /// The path's last component (`git-remote-https` for
    /// `/usr/libexec/git-core/git-remote-https`).
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
    /// The environment, `KEY=value` each.
    pub fn env(&self) -> Vec<&str> {
        self.envp.iter().map(String::as_str).collect()
    }
    /// Runs `program` (made by [`Processes::program`] or
    /// [`Processes::process`]) with this argv and environment.
    pub fn run(&self, program: &'static Program) -> Decision {
        Decision::Run(program)
    }
    /// Runs `program` with `argv` instead of the process's (`argv[0]`
    /// included): a script by its interpreter, `sh /path/to/script args`
    /// (see [`script`](Self::script)).
    pub fn run_as(&self, program: &'static Program, argv: &[&str]) -> Decision {
        Decision::RunAs(program, argv.iter().map(|a| String::from(*a)).collect())
    }
    /// The interpreter a script names on its `#!` line (`/bin/sh`), read
    /// with `contents` (the file at a path from the root, e.g. through the
    /// harness's file systems; a link isn't followed: `None`); `None` for
    /// anything else (a binary). As Linux does it, but the harness then
    /// decides what runs: `e.script(sh, interpreter)`.
    pub fn interpreter(
        &self,
        contents: impl Fn(&str) -> Option<purebin_machine::Bytes>,
    ) -> Option<String> {
        let data = contents(&self.full)?;
        let line = data.as_slice().strip_prefix(b"#!")?;
        let line = &line[..line.iter().position(|&b| b == b'\n').unwrap_or(line.len())];
        Some(String::from(
            core::str::from_utf8(line).ok()?.split_whitespace().next()?,
        ))
    }
    /// Runs the script at this path with `interpreter` (`sh`): argv
    /// `[name, path, args...]`, as the kernel does for a `#!` line.
    pub fn script(&self, interpreter: &'static Program, name: &str) -> Decision {
        let mut argv: Vec<&str> = alloc::vec![name, &self.path];
        argv.extend(self.argv.iter().skip(1).map(String::as_str));
        self.run_as(interpreter, &argv)
    }
    /// Fails with `errno`.
    pub fn refuse(&self, errno: Errno) -> Decision {
        Decision::Refuse(errno)
    }
}

struct Kind {
    program: &'static Program,
    setup: Setup,
    on_exec: Option<OnExec>,
}

struct Proc {
    process: &'static Process,
    parent: Option<&'static Process>,
    /// Its files (its parent's, shared).
    files: &'static Files,
    /// A `vfork` child that hasn't exec'd or exited: its parent waits.
    vfork: bool,
}

/// The programs and processes of processes that start others (see the
/// [module docs](self)).
pub struct Processes {
    kinds: RefCell<Vec<Kind>>,
    procs: RefCell<Vec<Proc>>,
    /// Every descriptor table a setup made (one per image: a pooled
    /// image's is reused with it).
    tables: RefCell<Vec<&'static Fds>>,
}

impl Processes {
    /// A new registry. Lives for the rest of the run.
    pub fn new() -> &'static Processes {
        let p: &'static Processes = Box::leak(Box::new(Processes {
            kinds: RefCell::default(),
            procs: RefCell::default(),
            tables: RefCell::default(),
        }));
        purebin_machine::subsystem::register_subsystem(p);
        p
    }

    /// Process `p` (made with [`Kernel::process`] or `program_at`) as the
    /// first of a tree of processes: its files over `root` (the processes
    /// it starts share them: mount more on what this returns), and its
    /// program's `setup` gives its syscall table (here and in children
    /// it starts with `vfork`).
    pub fn process(
        &'static self,
        p: &'static Process,
        root: impl Into<Mounted>,
        setup: impl Fn(&'static Process, &'static Fds, &'static Files) + 'static,
    ) -> &'static Files {
        let fds = Fds::new(p);
        let files = Files::new(fds, root);
        setup(p, fds, files);
        self.tables.borrow_mut().push(fds);
        self.kinds.borrow_mut().push(Kind {
            program: p.program(),
            setup: Rc::new(setup),
            on_exec: None,
        });
        self.procs.borrow_mut().push(Proc {
            process: p,
            parent: None,
            files,
            vfork: false,
        });
        files
    }

    /// A program named `name` for `elf`, run when an exec handler says so.
    pub fn program(
        &'static self,
        k: &mut Kernel,
        name: &'static str,
        elf: &'static [u8],
        setup: impl Fn(&'static Process, &'static Fds, &'static Files) + 'static,
    ) -> &'static Program {
        self.adopt(k.program(name, elf), setup)
    }

    /// As [`program`](Self::program), with the binary at `path` in each
    /// process's files ([`Kernel::program_at`]). An `execve` into it
    /// fails with `ENOENT` if the caller's files don't have it.
    pub fn program_at(
        &'static self,
        k: &mut Kernel,
        name: &'static str,
        path: &'static str,
        setup: impl Fn(&'static Process, &'static Fds, &'static Files) + 'static,
    ) -> &'static Program {
        self.adopt(k.program_at(name, path), setup)
    }

    /// A program made elsewhere (a tool's, `purebin_run::Tool::program`),
    /// whose processes start children through this registry: `setup`
    /// gives the syscall table of their `vfork` children (until they
    /// exec). Each of its processes says it [`started`](Self::started).
    pub fn adopt(
        &'static self,
        program: &'static Program,
        setup: impl Fn(&'static Process, &'static Fds, &'static Files) + 'static,
    ) -> &'static Program {
        self.kinds.borrow_mut().push(Kind {
            program,
            setup: Rc::new(setup),
            on_exec: None,
        });
        program
    }

    /// Process `p` of an [adopted](Self::adopt) program, with descriptor
    /// table `fds` and `files`, was set up (from its setup: a tool's
    /// process): its children inherit from that table, and share these
    /// files (its execution's).
    pub fn started(&'static self, p: &'static Process, fds: &'static Fds, files: &'static Files) {
        self.tables.borrow_mut().push(fds);
        let mut procs = self.procs.borrow_mut();
        match procs.iter_mut().find(|q| core::ptr::eq(q.process, p)) {
            Some(q) => q.files = files,
            None => procs.push(Proc {
                process: p,
                parent: None,
                files,
                vfork: false,
            }),
        }
    }

    /// `p`'s files.
    fn files_of(&self, p: &Process) -> Option<&'static Files> {
        self.procs
            .borrow()
            .iter()
            .find(|q| core::ptr::eq(q.process, p))
            .map(|q| q.files)
    }

    /// Who decides the `execve`s of `program`'s processes.
    pub fn on_exec(
        &'static self,
        program: &'static Program,
        handler: impl Fn(&Exec) -> Decision + 'static,
    ) -> &'static Processes {
        let mut kinds = self.kinds.borrow_mut();
        let kind = kinds
            .iter_mut()
            .find(|k| core::ptr::eq(k.program, program))
            .expect("on_exec: a program from Processes::program, program_at or adopt");
        kind.on_exec = Some(Rc::new(handler));
        self
    }

    fn setup_of(&self, program: &Program) -> Option<Setup> {
        self.kinds
            .borrow()
            .iter()
            .find(|k| core::ptr::eq(k.program, program))
            .map(|k| k.setup.clone())
    }

    /// `p`'s descriptor table (other than `not`: the old one, during an
    /// `execve`).
    fn fds_of(&self, p: &Process, not: Option<&Fds>) -> Option<&'static Fds> {
        self.tables
            .borrow()
            .iter()
            .copied()
            .find(|f| f.is_for(p) && !not.is_some_and(|n| core::ptr::eq(*f, n)))
    }

    /// An image for a process of `setup`'s program: a descriptor table,
    /// `files` shared with it, and the syscall table `setup` makes with
    /// them.
    fn set_up_image(&self, p: &'static Process, setup: &Setup, files: &'static Files) {
        let fds = Fds::new(p);
        setup(p, fds, files.share(fds));
        self.tables.borrow_mut().push(fds);
    }
}

/// The key a `vfork` parent waits on: its child.
fn vfork_key(child: &Process) -> u64 {
    child as *const Process as u64
}

/// The key a `wait4` waits on: the parent.
fn wait_key(parent: &Process) -> u64 {
    parent as *const Process as u64 + 1
}

use crate::thread::{
    CLONE_CHILD_CLEARTID, CLONE_CHILD_SETTID, CLONE_PARENT_SETTID, CLONE_THREAD, CLONE_VFORK,
    CLONE_VM,
};
const WNOHANG: u32 = 1;
const WEXITED: u32 = 4;
const WNOWAIT: u32 = 0x0100_0000;
const P_ALL: u32 = 0;
const P_PID: u32 = 1;
const SIGCHLD: i32 = 17;
const CLD_EXITED: i32 = 1;
const CLD_KILLED: i32 = 2;
/// A wait status: killed by signal 9.
const SIGKILL: u32 = 9;

/// Reads a NULL-terminated array of C strings (argv, envp).
fn strings(ctx: &Ctx<'_>, at: UserPtr<u64>) -> Result<Vec<String>, Errno> {
    let mut out = Vec::new();
    if at.is_null() {
        return Ok(out);
    }
    for i in 0..4096 {
        let p = at.add(i).read(ctx)?;
        if p == 0 {
            return Ok(out);
        }
        out.push(String::from_utf8_lossy(UserPtr::<u8>::new(p).cstr(ctx, 128 << 10)?).into_owned());
    }
    Err(Errno::E2BIG)
}

/// The handlers behind [`Processes`]' methods.
pub mod handlers {
    use super::*;

    handler! {
        /// `clone(flags, stack, parent_tid, tls, child_tid)`: threads
        /// (`CLONE_THREAD`) as [`purebin_posix::thread::clone`](crate::thread::clone);
        /// `CLONE_VM | CLONE_VFORK` makes a child process that runs in the
        /// caller's memory on `stack` until it execs or exits, while the
        /// caller waits; returns its pid. Without `CLONE_VM` (`fork`), the
        /// child gets a copy of the caller's memory (made at once) and the
        /// caller goes on. `CLONE_CHILD_SETTID`, `CLONE_CHILD_CLEARTID` and
        /// `CLONE_PARENT_SETTID` (glibc's fork) as on Linux.
        pub fn clone(this: &Processes, ctx, flags: u64, stack: u64, parent_tid: UserPtr<u32>, tls: u64, child_tid: UserPtr<u32>) -> SysResult {
            if flags & CLONE_THREAD != 0 {
                return crate::thread::spawn_thread(ctx, flags, stack, parent_tid, tls, child_tid);
            }
            let vfork = flags & (CLONE_VM | CLONE_VFORK) == CLONE_VM | CLONE_VFORK;
            let fork = flags & (CLONE_VM | CLONE_VFORK) == 0;
            let unknown = flags & !(CLONE_VM | CLONE_VFORK | CLONE_PARENT_SETTID | CLONE_CHILD_CLEARTID | CLONE_CHILD_SETTID | 0xff);
            if !(vfork || fork) || unknown != 0 {
                return Err(ctx.unsupported(Errno::EINVAL, format_args!("clone flags {flags:#x} for a child process (fork, or vfork: CLONE_VM | CLONE_VFORK)")));
            }
            let parent = ctx.caller();
            let (Some(setup), Some(pfds), Some(files)) = (this.setup_of(parent.program()), this.fds_of(parent, None), this.files_of(parent)) else {
                return Err(ctx.unsupported(Errno::ENOSYS, format_args!("a child of a program not made by purebin_posix::spawn::Processes")));
            };
            let frame = crate::thread::child_frame(ctx, stack);
            let set_up = |c: &'static Process| this.set_up_image(c, &setup, files);
            let start = |c: &'static Process| this.fds_of(c, None).expect("the child's table").inherit_from(pfds, false);
            let child = if vfork { parent.fork_vm(frame, set_up, start) } else { parent.fork(frame, set_up, start) };
            let pid = child.pid();
            // glibc's fork: the child's tid in its own memory, cleared when
            // it ends; the parent's copy, if asked for.
            if flags & CLONE_CHILD_SETTID != 0 && !child_tid.is_null() {
                child.write_user_u32(child_tid.addr(), pid as u32);
            }
            if flags & CLONE_CHILD_CLEARTID != 0 {
                purebin_machine::thread::set_clear_child_tid_of(pid, child_tid.addr());
            }
            if flags & CLONE_PARENT_SETTID != 0 && !parent_tid.is_null() {
                parent_tid.write(ctx, pid as u32)?;
            }
            this.procs.borrow_mut().push(Proc { process: child, parent: Some(parent), files, vfork });
            if vfork {
                ctx.block(vfork_key(child), None, OnWake::Return(pid));
            }
            Ok(pid)
        }
    }

    handler! {
        /// `execve(path, argv, envp)`: asks the caller's program's exec
        /// handler (see the [module docs](super)). On "run", the image is
        /// replaced (same pid; descriptors without `O_CLOEXEC` stay) and a
        /// `vfork` parent goes on; on "refuse", that errno.
        pub fn execve(this: &Processes, ctx, path: UserPtr<u8>, argv: UserPtr<u64>, envp: UserPtr<u64>) -> SysResult {
            let path = String::from_utf8_lossy(path.cstr(ctx, 4096)?).into_owned();
            let full = if path.starts_with('/') {
                path.clone()
            } else {
                let cwd = ctx.caller().cwd();
                String::from_utf8_lossy(&[&b"/"[..], cwd, if cwd.is_empty() { b"" } else { b"/" }, path.strip_prefix("./").unwrap_or(&path).as_bytes()].concat()).into_owned()
            };
            let e = Exec { path, full, argv: strings(ctx, argv)?, envp: strings(ctx, envp)? };
            let path = &e.path;
            let me = ctx.caller();
            // A binary whose bytes aren't here yet (a tree read from the
            // action cache): run once they are.
            if let Some(files) = this.files_of(me) {
                match files.fetch_at(e.full.as_bytes()) {
                    Ok(()) => {}
                    Err(Some(key)) => {
                        ctx.block_for_host(key, None, OnWake::Restart);
                        return Ok(0);
                    }
                    Err(None) => {
                        let full = e.full.trim_start_matches('/').as_bytes().to_vec();
                        return Err(files.lost(ctx, &full));
                    }
                }
            }
            let on_exec = this.kinds.borrow().iter().find(|k| core::ptr::eq(k.program, me.program())).and_then(|k| k.on_exec.clone());
            let decision = match on_exec {
                Some(f) => f(&e),
                None => Decision::Refuse(Errno::EACCES),
            };
            let (program, run_as) = match decision {
                Decision::Refuse(err) => {
                    purebin_machine::klog!("{}exec {path}: refused ({})", purebin_machine::process::Label, purebin_machine::syscall::errno_name(err));
                    return Err(err);
                }
                Decision::Run(t) => (t, None),
                Decision::RunAs(t, argv) => (t, Some(argv)),
            };
            let (Some(setup), Some(old), Some(files)) = (this.setup_of(program), this.fds_of(me, None), this.files_of(me)) else {
                return Err(ctx.unsupported(Errno::ENOEXEC, format_args!("exec {path}: not a program made by purebin_posix::spawn::Processes")));
            };
            // Its binary, as the caller's files have it (the new image's
            // setup decides; mostly the same files): else nothing changes.
            if program.binary_for(me).is_none() {
                return Err(Errno::ENOENT);
            }
            // The first arguments (a compiler's file list can be hundreds).
            const SHOWN: usize = 6;
            let args = e.argv.get(1..).unwrap_or(&[]);
            let more = match args.len().saturating_sub(SHOWN) {
                0 => String::new(),
                n => alloc::format!(" (+{n} more)"),
            };
            purebin_machine::klog!("{}exec {path} {:?}{more}: runs {}{}", purebin_machine::process::Label, &args[..args.len().min(SHOWN)], program.name(), run_as.as_ref().map_or(String::new(), |a| alloc::format!(" as {a:?}")));
            let argv: Vec<&str> = run_as.as_ref().unwrap_or(&e.argv).iter().map(String::as_str).collect();
            me.exec(program, &argv, &e.env(), |p| this.set_up_image(p, &setup, files), |p| this.fds_of(p, Some(old)).expect("the new image's table").inherit_from(old, true));
            let vfork_parent = {
                let mut procs = this.procs.borrow_mut();
                let q = procs.iter_mut().find(|q| core::ptr::eq(q.process, me)).expect("a known process");
                core::mem::take(&mut q.vfork)
            };
            if vfork_parent {
                purebin_machine::thread::wake(vfork_key(me), 1);
            }
            Ok(0)
        }
    }

    handler! {
        /// `wait4(pid, status, options, rusage)`: waits for a child (`pid`
        /// -1: any) to end and reaps it; its pid, and in `status` its exit
        /// code (`code << 8`), or for a run the kernel aborted signal 9
        /// (`SIGKILL`, as Linux reports a process it killed). `WNOHANG`: 0
        /// if none has ended.
        /// `ECHILD` without children. rusage is zeroed.
        pub fn wait4(this: &Processes, ctx, pid: i32, status: UserPtr<u32>, options: u32, rusage: UserPtr<[u64; 18]>) -> SysResult {
            if pid < -1 || pid == 0 {
                return Err(ctx.unsupported(Errno::EINVAL, format_args!("wait4 for a process group ({pid})")));
            }
            let me = ctx.caller();
            let Some((child, ended)) = this.ended_child(me, (pid != -1).then_some(pid as u64))? else {
                if options & WNOHANG != 0 {
                    return Ok(0);
                }
                ctx.block(wait_key(me), None, OnWake::Restart);
                return Ok(0);
            };
            if !status.is_null() {
                status.write(ctx, match ended {
                    Ended::Exited(code) => (code & 0xff) << 8,
                    Ended::Killed(signal) => signal & 0x7f,
                    // Killed by the kernel: as Linux reports SIGKILL.
                    Ended::Aborted(_) => SIGKILL,
                })?;
            }
            if !rusage.is_null() {
                rusage.write(ctx, [0; 18])?;
            }
            let pid = child.pid();
            this.reap(child);
            Ok(pid)
        }
    }

    handler! {
        /// `waitid(idtype, id, infop, options, rusage)`: as `wait4`, for a
        /// child (`P_PID`) or any (`P_ALL`), which must have ended
        /// (`WEXITED`; stopped or continued ones are UNSUPPORTED); `infop`
        /// (if not null) gets `SIGCHLD`, how it ended (`CLD_EXITED` and its
        /// code, or `CLD_KILLED` and `SIGKILL`) and its pid. `WNOHANG`: a
        /// zero pid if none has ended; `WNOWAIT`: it isn't reaped. rusage
        /// is zeroed.
        pub fn waitid(this: &Processes, ctx, idtype: u32, id: u32, infop: UserPtr<[i32; 32]>, options: u32, rusage: UserPtr<[u64; 18]>) -> SysResult {
            if options & !(WEXITED | WNOHANG | WNOWAIT) != 0 || options & WEXITED == 0 {
                return Err(ctx.unsupported(Errno::EINVAL, format_args!("waitid options {options:#x} (only WEXITED, WNOHANG, WNOWAIT)")));
            }
            let pid = match idtype {
                P_ALL => None,
                P_PID => Some(u64::from(id)),
                _ => return Err(ctx.unsupported(Errno::EINVAL, format_args!("waitid for a process group or pidfd (idtype {idtype})"))),
            };
            let me = ctx.caller();
            let mut info = [0i32; 32];
            let Some((child, ended)) = this.ended_child(me, pid)? else {
                if options & WNOHANG != 0 {
                    if !infop.is_null() {
                        infop.write(ctx, info)?;
                    }
                    return Ok(0);
                }
                ctx.block(wait_key(me), None, OnWake::Restart);
                return Ok(0);
            };
            if !infop.is_null() {
                info[0] = SIGCHLD;
                (info[2], info[6]) = match ended {
                    Ended::Exited(code) => (CLD_EXITED, (code & 0xff) as i32),
                    Ended::Killed(signal) => (CLD_KILLED, signal as i32),
                    Ended::Aborted(_) => (CLD_KILLED, SIGKILL as i32),
                };
                info[4] = child.pid() as i32;
                infop.write(ctx, info)?;
            }
            if !rusage.is_null() {
                rusage.write(ctx, [0; 18])?;
            }
            if options & WNOWAIT == 0 {
                this.reap(child);
            }
            Ok(0)
        }
    }

    handler! {
        /// `kill(pid, sig)`: ends the caller's child `pid` (its parent
        /// reaps it: killed by `sig`, `wait4`, `waitid`); signal 0 only
        /// asks whether it's there. `ESRCH` if it isn't a child of the
        /// caller still running. Shortcut: signals aren't delivered, so
        /// any signal ends the child (no handler runs); other processes
        /// and process groups (`pid` ≤ 0) are UNSUPPORTED.
        pub fn kill(this: &Processes, ctx, pid: i32, sig: u32) -> SysResult {
            if pid <= 0 {
                return Err(ctx.unsupported(Errno::EPERM, format_args!("kill of a process group ({pid})")));
            }
            if sig > 64 {
                return Err(Errno::EINVAL);
            }
            let me = ctx.caller();
            let child = this.procs.borrow().iter().find(|q| q.parent.is_some_and(|p| core::ptr::eq(p, me)) && q.process.pid() == pid as u64).map(|q| q.process);
            let Some(child) = child.filter(|c| c.is_running()) else { return Err(Errno::ESRCH) };
            if sig != 0 {
                child.kill(sig);
            }
            Ok(0)
        }
    }

    handler! {
        /// `getppid()`: the parent's pid; 0 for a program started at boot.
        pub fn getppid(this: &Processes, ctx) -> SysResult {
            let me = ctx.caller();
            Ok(this.procs.borrow().iter().find(|q| core::ptr::eq(q.process, me)).and_then(|q| q.parent).map_or(0, |p| p.pid()))
        }
    }
}

impl Processes {
    /// A child of `me` (with pid `pid`, or any) that ended, and how; none
    /// yet; `ECHILD` if it has no such child.
    fn ended_child(
        &self,
        me: &Process,
        pid: Option<u64>,
    ) -> Result<Option<(&'static Process, Ended)>, Errno> {
        let procs = self.procs.borrow();
        let mine: Vec<&Proc> = procs
            .iter()
            .filter(|q| {
                q.parent.is_some_and(|p| core::ptr::eq(p, me))
                    && pid.is_none_or(|pid| q.process.pid() == pid)
            })
            .collect();
        if mine.is_empty() {
            return Err(Errno::ECHILD);
        }
        Ok(mine
            .iter()
            .find_map(|q| q.process.ended().map(|e| (q.process, e))))
    }

    /// Lets go of `child`, which ended (its parent waited for it).
    fn reap(&self, child: &'static Process) {
        self.procs
            .borrow_mut()
            .retain(|q| !core::ptr::eq(q.process, child));
        child.release();
    }
}

impl Subsystem for Processes {
    /// A child exited: its parent's `wait4` (and, before an exec, its
    /// `vfork`) goes on.
    fn process_exited(&self, process: &'static Process) {
        let (parent, vfork) = {
            let mut procs = self.procs.borrow_mut();
            let Some(q) = procs.iter_mut().find(|q| core::ptr::eq(q.process, process)) else {
                return;
            };
            (q.parent, core::mem::take(&mut q.vfork))
        };
        if vfork {
            purebin_machine::thread::wake(vfork_key(process), 1);
        }
        if let Some(parent) = parent {
            purebin_machine::thread::wake(wait_key(parent), usize::MAX);
            parent.raise(SIGCHLD as u32);
        }
    }
}
