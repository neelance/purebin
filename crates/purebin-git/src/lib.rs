//! Git checkouts: the tree of a repository at a commit, a branch or a tag,
//! fetched by git (nixpkgs' gitMinimal, from the Nix binary cache) as a
//! shallow clone, cached by commit.
//!
//! ```ignore
//! let downloads = purebin_fetch::download::Downloads::new(k, cache, net, purebin_posix::host_entropy!());
//! downloads.allow(purebin_net::outbound!("cache.nixos.org", 443));  // git's store paths
//! let nix = purebin_fetch::nix::Nix::new(downloads);
//! let git = purebin_git::Git::new(k, nix, net, purebin_posix::host_entropy!());
//! git.allow(purebin_net::outbound!("github.com", 443));            // where git may connect
//! let rev = purebin::kernel_arg!("rev").unwrap_or("main");     // not part of the kernel image
//! let src = git.checkout("https://github.com/owner/repo", rev);
//! files.mount("/src", src.tree());                              // read-only; empty until it's here
//! p.start_after(src);
//! ```
//!
//! **Resolving**: a full commit id (40 hex digits) is used as it is: with
//! a cache hit, no network at all (git isn't even fetched). Anything else
//! is looked up on the remote every time (`git ls-remote`): `HEAD`, a
//! branch, a tag (the commit it points to) or a full ref name. Never
//! cached: a branch moves.
//!
//! **Caching**: the tree of a commit is a record `downloads/<key>` (`tree
//! <sha256>`, the action cache's tree format) keyed by the commit id only,
//! so every kernel and every checkout of the same commit shares it.
//!
//! **Fetching**: `git clone --depth 1 --revision <commit> <url>`, into
//! the fetcher's own files; the checkout without `.git` is the tree. git
//! checks every object against its id while it indexes the pack, so the
//! commit id pins the content; the kernel checks that the clone's `HEAD`
//! is that commit. Checkouts of one `Git` run one after another.
//!
//! **The fetcher**: git ([`GIT`], with nixpkgs' CA bundle [`CACERT`]),
//! fetched by [`purebin_fetch::nix`](purebin_fetch::nix) when a checkout needs it, as
//! processes ([`sys::spawn`](purebin_posix::spawn)): git with its files (a
//! repository per checkout) and pipes, starting git again (`index-pack`,
//! `rev-list`) and `git-remote-https`, the only one with sockets (to the
//! hosts the harness allows, [`Git::allow`]), the host clock (certificate
//! dates) and real randomness (TLS keys).
//!
//! A checkout that can't be had (no such ref, git failed) is logged; its
//! tree stays empty and programs waiting for it don't start.
//!
//! Shortcuts: file modes aren't kept (purebin's files have none: no
//! executable bits); submodules and LFS files aren't fetched; SHA-1
//! repositories only; the clone stays in RAM (the tree uses its files).

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::hash::sha256;
use purebin::kernel::{Kernel, Program, StartSignal, Subsystem};
use purebin_host::cache::{Cache, hex};
use purebin_fetch::download::Later;
use purebin::{leak, leak_str};
use purebin_posix::fd::{Fds, O_WRONLY, Open, S_IFDIR, S_IFLNK};
use purebin_posix::fs::{Access, FileSystem, Files, Ram};
use purebin_net::{HostOutbound, Net, Sockets};
use purebin_fetch::nix::{Closure, Nix};
use purebin_posix::random::HostEntropy;
use purebin::syscall::Errno;

/// The fetcher: nixpkgs' gitMinimal 2.56.0 for aarch64-linux (Hydra build
/// 352370942).
pub const GIT: &str = "/nix/store/lq3vw8dbnfxql6crlx2jfinppdpgz9j6-git-minimal-2.56.0";
/// Mozilla's CA bundle for it: the fetcher's (nixpkgs' cacert 3.131.1).
pub use purebin_fetch::download::CACERT;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    /// Waiting for its turn (and for the hosts' names).
    Queued,
    /// git lists the remote's refs.
    Resolving,
    /// Look in the cache, else clone.
    Lookup,
    /// git clones.
    Cloning,
    Done,
    Failed,
}

/// A repository at a revision (see the [module docs](self)).
pub struct Checkout {
    url: &'static str,
    rev: &'static str,
    /// Its number: the clone's directory (`/repo<n>`).
    n: usize,
    commit: RefCell<Option<String>>,
    tree: &'static Later,
    phase: Cell<Phase>,
    waiting: RefCell<Vec<&'static Program>>,
}

impl Checkout {
    /// The checkout's files, read-only (empty until it's here).
    pub fn tree(&self) -> &'static dyn FileSystem {
        self.tree
    }

    /// The commit id the revision resolved to, once known.
    pub fn commit(&self) -> Option<String> {
        self.commit.borrow().clone()
    }

    /// True once the tree is here.
    pub fn done(&self) -> bool {
        self.phase.get() == Phase::Done
    }

    /// True if it couldn't be had (logged).
    pub fn failed(&self) -> bool {
        self.phase.get() == Phase::Failed
    }

    /// The cache's record for this commit's tree (its name in `downloads`).
    fn key(commit: &str) -> Vec<u8> {
        hex(&sha256(format!("git\0{commit}").as_bytes())).into_bytes()
    }

    fn fail(&self, why: &str) {
        purebin::klog!("git: {} at {}: {why}", self.url, self.rev);
        self.phase.set(Phase::Failed);
    }

    fn finish(&self, tree: &'static Ram) {
        self.tree.fill(tree);
        self.phase.set(Phase::Done);
        let waiting: Vec<_> = self.waiting.borrow_mut().drain(..).collect();
        for p in waiting {
            p.start();
        }
    }
}

impl StartSignal for Checkout {
    fn add_waiting(&self, program: &'static Program) {
        if self.done() {
            program.start();
        } else {
            self.waiting.borrow_mut().push(program);
        }
    }

    fn ready(&self) -> bool {
        self.done()
    }
}

/// git's run: what it does.
enum Run {
    Refs(&'static Checkout),
    Clone(&'static Checkout),
}

/// A kernel's git checkouts and their fetcher (see the [module docs](self)).
pub struct Git {
    cache: &'static Cache,
    net: &'static Net,
    root: &'static Ram,
    /// `/out`: git's stdout, made by the kernel before each run (not in
    /// the root, which starts fresh at each run).
    out: &'static Ram,
    /// git's descriptor table (its stdout goes to `/out/stdout`).
    fds: &'static Cell<Option<&'static Fds>>,
    /// Where `git-remote-https` may connect.
    outbound: &'static RefCell<Vec<&'static HostOutbound>>,
    git: &'static Program,
    /// git's and the CA bundle's closures (fetched on first need).
    closures: [&'static Closure; 2],
    checkouts: RefCell<Vec<&'static Checkout>>,
    running: RefCell<Option<Run>>,
}

/// Holds git until a run starts it.
struct Held;

impl StartSignal for Held {
    fn add_waiting(&self, _program: &'static Program) {}
}

impl Git {
    /// Checkouts with trees in the cache, fetched over `net` by git from
    /// `nix`'s store (whose downloads must allow `cache.nixos.org`), with
    /// real randomness for TLS (`entropy`: `purebin_posix::host_entropy!()`,
    /// written in the harness). Lives for the rest of the run.
    pub fn new(k: &mut Kernel, nix: &'static Nix, net: &'static Net, entropy: &'static HostEntropy) -> &'static Git {
        let cache = nix.cache();
        let (git, cacert) = (nix.closure(GIT), nix.closure(CACERT));
        let root = Ram::new();
        root.dir("/root").dir("/tmp");
        let out = Ram::new();
        root.file("/root/.gitconfig", b"[init]\n\ttemplateDir =\n[advice]\n\tdetachedHead = false\n");
        let store = nix.store();
        let files_for = move |fds: &'static Fds| {
            let files = Files::new(fds, root);
            files.mount("/out", out);
            files.mount("/dev", purebin_posix::fs::Dev::new());
            files.mount("/nix/store", store);
            files
        };
        let outbound: &'static RefCell<Vec<&'static HostOutbound>> = Box::leak(Box::default());
        let procs = purebin_posix::spawn::Processes::new();
        use purebin_posix as sys;

        // What both get: memory, files, descriptors, ids.
        let common = move |p: &'static Program, fds: &'static Fds, files: &'static Files| {
            purebin::syscalls!(p, {
                SET_TID_ADDRESS => sys::process::set_tid_address,
                SET_ROBUST_LIST => sys::thread::set_robust_list,
                RSEQ            => sys::thread::rseq_unavailable,
                PRLIMIT64       => sys::process::prlimit64,
                BRK             => sys::mem::brk,
                MMAP            => fds.mmap(), // the loader maps the libraries
                MUNMAP          => sys::mem::munmap,
                MREMAP          => sys::mem::mremap_copy,
                MPROTECT        => sys::ignore,
                MADVISE         => sys::ignore,
                RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
                RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
                GETPID          => sys::process::getpid,
                GETPPID         => procs.getppid(),
                GETUID          => sys::process::getuid_root,
                GETEUID         => sys::process::getuid_root,
                GETGID          => sys::process::getuid_root,
                GETEGID         => sys::process::getuid_root,
                UNAME           => sys::process::uname,
                IOCTL           => sys::console::ioctl_not_a_tty,
                OPENAT          => files.openat(),
                NEWFSTATAT      => files.newfstatat(),
                STATX           => files.statx(),
                FACCESSAT       => files.faccessat(),
                FACCESSAT2      => files.faccessat(),
                MKDIRAT         => files.mkdirat(),
                UNLINKAT        => files.unlinkat(),
                RENAMEAT        => files.renameat(),
                RENAMEAT2       => files.renameat(),
                LINKAT          => files.linkat(),
                SYMLINKAT       => files.symlinkat(),
                READLINKAT      => files.readlinkat(),
                FCHMODAT        => files.fchownat_fchmodat_ignore(),
                GETCWD          => files.getcwd(),
                CHDIR           => files.chdir(),
                READ            => fds.read(),
                READV           => fds.readv(),
                WRITE           => fds.write(),
                WRITEV          => fds.writev(),
                PREAD64         => fds.pread64(),
                LSEEK           => fds.lseek(),
                FCNTL           => fds.fcntl(),
                FSTAT           => fds.fstat(),
                GETDENTS64      => fds.getdents64(),
                CLOSE           => fds.close(),
                DUP             => fds.dup(),
                DUP3            => fds.dup3(),
                FTRUNCATE       => fds.ftruncate(),
                FSYNC           => sys::ignore,
                FUTEX           => sys::thread::futex,
                EXIT            => sys::thread::exit_thread,
                GETTID          => sys::thread::gettid,
                EXIT_GROUP      => sys::process::exit,
            });
        };

        // git-remote-https: HTTPS to the allowed hosts (only).
        let remote = procs.template(k, "git-remote-https", b"", move |p, fds| {
            let files = files_for(fds);
            common(p, fds, files);
            let sockets = Sockets::new(net, fds);
            for dest in outbound.borrow().iter() {
                sockets.allow_outbound(dest);
            }
            let entropy = sys::random::Entropy::open(entropy);
            let poll = sys::poll::Poll::new(fds);
            purebin::syscalls!(p, {
                CLOCK_GETTIME   => sys::time::clock_gettime_host, // certificate dates
                GETTIMEOFDAY    => sys::time::gettimeofday_host,
                GETRANDOM       => entropy.getrandom(),           // TLS keys
                SOCKET          => sockets.socket(),
                CONNECT         => sockets.connect(),
                SHUTDOWN        => sockets.shutdown(),
                SENDTO          => sockets.sendto(),
                RECVFROM        => sockets.recvfrom(),
                SETSOCKOPT      => sockets.setsockopt(),
                GETSOCKOPT      => sockets.getsockopt(),
                GETSOCKNAME     => sockets.getsockname(),
                GETPEERNAME     => sockets.getpeername(),
                PPOLL           => poll.ppoll(),
                PSELECT6        => poll.pselect6(),
                EVENTFD2        => poll.eventfd2(),
                EPOLL_CREATE1   => poll.epoll_create1(),
                EPOLL_CTL       => poll.epoll_ctl(),
                EPOLL_PWAIT     => poll.epoll_pwait(),
                CLONE           => sys::thread::clone, // threads only
                CLONE3          => sys::thread::clone3,
            });
        });

        // git: its files, pipes to its children, git again and the HTTPS
        // helper as children; no network.
        let fds_cell: &'static Cell<Option<&'static Fds>> = Box::leak(Box::new(Cell::new(None)));
        let p = procs.program_later(k, &["git"], move |p, fds| {
            fds_cell.set(Some(fds));
            common(p, fds, files_for(fds));
            let pipes = sys::pipe::Pipes::new(fds);
            let poll = sys::poll::Poll::new(fds);
            purebin::syscalls!(p, {
                CLOCK_GETTIME   => sys::time::clock_gettime,
                GETTIMEOFDAY    => sys::time::gettimeofday,
                GETRANDOM       => sys::random::getrandom_deterministic, // temporary file names
                SOCKET          => sys::unavailable, // glibc asks nscd first
                PIPE2           => pipes.pipe2(),
                PPOLL           => poll.ppoll(),
                CLONE           => procs.clone(),
                CLONE3          => sys::unavailable, // glibc then uses clone
                EXECVE          => procs.execve(),
                WAIT4           => procs.wait4(),
                SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
                SYSINFO         => sys::process::sysinfo,
                MEMBARRIER      => sys::ignore, // one CPU: every barrier holds already
                SETITIMER       => sys::ignore, // the progress display's timer (no signals: never fires)
            });
        });
        p.named("git");
        p.env(Box::leak(alloc::vec!["HOME=/root", "GIT_CONFIG_NOSYSTEM=1", "GIT_TERMINAL_PROMPT=0", leak_str(format!("SSL_CERT_FILE={CACERT}/etc/ssl/certs/ca-bundle.crt").as_bytes())].into_boxed_slice()));
        git.binary_for(p, "bin/git").binary_for_template(remote, "libexec/git-core/git-remote-http");
        let git_t = p.template();
        let git_core: &'static str = leak_str(format!("{GIT}/libexec/git-core/").as_bytes());
        procs.on_exec(git_t, move |e| match e.full_path() {
            path if path == format!("{git_core}git-remote-https") => e.run(remote),
            path if path.starts_with(git_core) => e.run(git_t), // git's commands (links to git)
            _ => e.refuse(Errno::ENOENT),
        });
        p.start_after(&Held);
        let git: &'static Git = Box::leak(Box::new(Git {
            cache,
            net,
            root,
            out,
            fds: fds_cell,
            outbound,
            git: p,
            closures: [git, cacert],
            checkouts: RefCell::default(),
            running: RefCell::new(None),
        }));
        purebin::kernel::register_subsystem(git);
        git
    }

    /// git may connect to `dest` (and to nothing else outside).
    pub fn allow(&self, dest: &'static HostOutbound) -> &Self {
        self.net.want_outbound(dest); // resolved at boot: /etc/hosts
        self.outbound.borrow_mut().push(dest);
        self
    }

    /// The repository at `url` (`https://...`) at revision `rev`: a commit
    /// id, `HEAD`, a branch, a tag or a full ref name. Lives for the rest
    /// of the run.
    pub fn checkout(&'static self, url: &'static str, rev: &'static str) -> &'static Checkout {
        let n = self.checkouts.borrow().len();
        let c: &'static Checkout = Box::leak(Box::new(Checkout {
            url,
            rev,
            n,
            commit: RefCell::new(None),
            tree: Later::new(),
            phase: Cell::new(Phase::Queued),
            waiting: RefCell::default(),
        }));
        self.checkouts.borrow_mut().push(c);
        c
    }

    /// Starts git with `argv`, its stdout into `/out/stdout`.
    fn start(&self, argv: Vec<String>, run: Run) {
        let argv: Vec<&'static str> = argv.iter().map(|a| leak_str(a.as_bytes())).collect();
        self.root.file("/etc/hosts", leak(self.net.hosts_file()));
        self.out.file("/stdout", b"");
        let node = self.out.lookup(b"stdout").expect("git: /out/stdout");
        let file = self.out.open(node, Access { read: false, write: true }).expect("git: /out/stdout");
        self.fds.get().expect("git: its descriptors").stdout(Open::new(file, O_WRONLY));
        self.git.set_argv(Box::leak(argv.into_boxed_slice()));
        *self.running.borrow_mut() = Some(run);
        if self.git.is_waiting() { self.git.start() } else { self.git.restart() }
    }

    /// What git wrote to its stdout.
    fn stdout(&self) -> String {
        let data = self.out.lookup(b"stdout").ok().and_then(|n| self.out.contents(n)).unwrap_or(b"");
        String::from_utf8_lossy(data).into_owned()
    }

    /// `rev`'s commit in `git ls-remote` output: lines `<id>\t<ref>`; an
    /// annotated tag also has `<commit>\t<ref>^{}` (what it points to).
    fn resolve(refs: &str, rev: &str) -> Option<String> {
        let wanted = [String::from(rev), format!("refs/heads/{rev}"), format!("refs/tags/{rev}")];
        let id_of = |name: &str| refs.lines().find_map(|l| l.split_once('\t').filter(|(_, n)| *n == name).map(|(id, _)| String::from(id)));
        wanted.iter().find_map(|w| id_of(&format!("{w}^{{}}")).or_else(|| id_of(w)))
    }

    /// The commit's tree from the cache.
    fn from_cache(&self, commit: &str) -> Option<&'static Ram> {
        let record = self.cache.client.borrow_mut().read_file(&[b"downloads/", &Checkout::key(commit)[..]].concat()).ok()?;
        let tree = record.strip_prefix(b"tree ")?.trim_ascii();
        self.cache.get_tree(tree)
    }

    /// The clone in `/repo<n>` as a tree without `.git`, if its `HEAD` is
    /// `commit`.
    fn take_clone(&self, c: &Checkout, commit: &str) -> Result<&'static Ram, String> {
        let root = self.root.view(); // what git wrote
        let dir = format!("repo{}", c.n);
        let head = root.lookup(format!("{dir}/.git/HEAD").as_bytes()).ok().and_then(|n| root.contents(n)).unwrap_or(b"");
        if head.trim_ascii() != commit.as_bytes() {
            return Err(format!("the clone's HEAD is {:?}, not {commit}", String::from_utf8_lossy(head.trim_ascii())));
        }
        let tree = Ram::new();
        let mut todo = alloc::vec![dir.clone().into_bytes()];
        while let Some(at) = todo.pop() {
            let node = root.lookup(&at).map_err(|e| format!("{}: {e:?}", String::from_utf8_lossy(&at)))?;
            for (name, child) in root.children(node) {
                if at == dir.as_bytes() && name == b".git" {
                    continue;
                }
                let path = [&at[..], b"/", &name[..]].concat();
                let rel = leak_str(&path[dir.len()..]); // "/..." inside the tree
                match root.stat(child).mode & 0o170000 {
                    S_IFDIR => {
                        tree.dir(rel);
                        todo.push(path);
                    }
                    S_IFLNK => {
                        tree.symlink(rel, leak_str(root.readlink(child).unwrap_or(b"")));
                    }
                    // A copy: git's next run starts an empty layer.
                    _ => {
                        tree.file(rel, leak(root.contents(child).unwrap_or(b"").to_vec()));
                    }
                }
            }
        }
        Ok(tree)
    }

    /// The next step of checkout `c`. True if something happened.
    fn step(&self, c: &'static Checkout) -> bool {
        match c.phase.get() {
            Phase::Queued => {
                if c.rev.len() == 40 && c.rev.bytes().all(|b| b.is_ascii_hexdigit()) {
                    *c.commit.borrow_mut() = Some(c.rev.to_ascii_lowercase());
                    c.phase.set(Phase::Lookup);
                    return true;
                }
                if !self.ready() {
                    return false;
                }
                purebin::klog!("git: resolving {} at {}", c.url, c.rev);
                self.start(["git", "ls-remote", c.url].map(String::from).into(), Run::Refs(c));
                c.phase.set(Phase::Resolving);
                true
            }
            Phase::Lookup => {
                let commit = c.commit().expect("git: a commit");
                if let Some(tree) = self.from_cache(&commit) {
                    purebin::klog!("git: {} at {} ({commit}) from the cache", c.url, c.rev);
                    c.finish(tree);
                    return true;
                }
                if !self.ready() {
                    return false;
                }
                purebin::klog!("git: cloning {} at {commit}", c.url);
                let dir = format!("/repo{}", c.n);
                self.start(["git", "clone", "-q", "--depth", "1", "--revision", &commit, c.url, &dir].map(String::from).into(), Run::Clone(c));
                c.phase.set(Phase::Cloning);
                true
            }
            Phase::Resolving | Phase::Cloning | Phase::Done | Phase::Failed => false,
        }
    }

    /// True once git can run: its store paths are here (fetched when a
    /// checkout first needs them) and the hosts' names resolved.
    fn ready(&self) -> bool {
        for c in self.closures {
            c.fetch();
        }
        self.closures.iter().all(|c| c.ready()) && self.net.outbound_resolved()
    }

    /// git exited with `status` after `run`.
    fn finished(&self, run: Run, status: u32) {
        match run {
            Run::Refs(c) => {
                if status != 0 {
                    return c.fail(&format!("listing the remote's refs failed (exit {status})"));
                }
                match Self::resolve(&self.stdout(), c.rev) {
                    Some(commit) => {
                        purebin::klog!("git: {} at {} is {commit}", c.url, c.rev);
                        *c.commit.borrow_mut() = Some(commit);
                        c.phase.set(Phase::Lookup);
                    }
                    None => c.fail("no such branch, tag or ref on the remote"),
                }
            }
            Run::Clone(c) => {
                if status != 0 {
                    return c.fail(&format!("the clone failed (exit {status})"));
                }
                let commit = c.commit().expect("git: a commit");
                match self.take_clone(c, &commit) {
                    Ok(tree) => {
                        let stored = self.cache.put_tree(tree).and_then(|t| self.cache.put(b"downloads", &Checkout::key(&commit), format!("tree {}\n", hex(&t)).as_bytes()));
                        if let Err(e) = stored {
                            purebin::klog!("git: storing {commit} in the cache failed: errno {}", e.0);
                        }
                        purebin::klog!("git: {} at {commit} checked out", c.url);
                        c.finish(tree);
                    }
                    Err(why) => c.fail(&why),
                }
            }
        }
    }
}

impl Subsystem for Git {
    fn idle(&self) -> bool {
        if self.running.borrow().is_some() {
            let Some(status) = self.git.exit_status() else { return false };
            let run = self.running.borrow_mut().take().unwrap();
            self.finished(run, status);
            return true;
        }
        // One at a time: the first checkout that isn't done.
        let next = self.checkouts.borrow().iter().copied().find(|c| !matches!(c.phase.get(), Phase::Done | Phase::Failed));
        next.is_some_and(|c| self.step(c))
    }

    fn keeps_alive(&self) -> bool {
        // Waiting for git's store paths, the hosts' names (DNS) or git.
        self.checkouts.borrow().iter().any(|c| !matches!(c.phase.get(), Phase::Done | Phase::Failed))
    }
}
