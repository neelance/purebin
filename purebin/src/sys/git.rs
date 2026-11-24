//! Git checkouts: the tree of a repository at a commit, a branch or a tag,
//! fetched by a restricted program (gitoxide's `gix`) as a shallow clone,
//! cached by commit.
//!
//! ```ignore
//! let git = sys::git::Git::new(k, cache, net, purebin::host_entropy!());
//! git.allow(purebin::outbound!("github.com", 443));            // where gix may connect
//! let rev = purebin::kernel_arg!("rev").unwrap_or("main");     // not part of the kernel image
//! let src = git.checkout("https://github.com/owner/repo", rev);
//! files.mount("/src", src.tree());                              // read-only; empty until it's here
//! p.start_after(src);
//! ```
//!
//! **Resolving**: a full commit id (40 hex digits) is used as it is: with
//! a cache hit, no network at all. Anything else is looked up on the
//! remote every time (`gix remote refs`, the remote's `git ls-remote`):
//! `HEAD`, a branch, a tag (its commit, if the server names it) or a full
//! ref name. Never cached: a branch moves.
//!
//! **Caching**: the tree of a commit is a record `downloads/<key>` (`tree
//! <sha256>`, the action cache's tree format) keyed by the commit id only,
//! so every kernel and every checkout of the same commit shares it.
//!
//! **Fetching**: `gix clone --depth 1 --revision <commit> <url>`, into
//! the fetcher's own files; the checkout without `.git` is the tree. gix
//! checks every object against its id while it unpacks, so the commit id
//! pins the content; the kernel checks that the clone's `HEAD` is that
//! commit. Checkouts of one `Git` run one after another.
//!
//! **The fetcher**: `gix` (`tools/gix`, fetched by `tools/gix/fetch.sh`,
//! pinned by SHA-256) with its own syscall table here: its files (a
//! repository per checkout, Mozilla's CA certificates as the system's
//! bundle), sockets that may reach only the hosts the harness allows
//! ([`Git::allow`]), the host clock (certificate dates) and real
//! randomness (TLS keys).
//!
//! A checkout that can't be had (no such ref, gix failed) is logged; its
//! tree stays empty and programs waiting for it don't start.
//!
//! Shortcuts: file modes aren't kept (purebin's files have none: no
//! executable bits); submodules and LFS files aren't fetched; SHA-1
//! repositories only; the clone stays in RAM (the tree uses its files).

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use crate::hash::sha256;
use crate::kernel::{Kernel, Program, StartSignal, Subsystem};
use crate::sys::cache::{Cache, hex};
use crate::sys::download::{Later, leak, leak_str};
use crate::sys::fd::{Fds, O_WRONLY, Open, S_IFDIR, S_IFLNK};
use crate::sys::fs::{Access, FileSystem, Files, Ram};
use crate::sys::net::{HostOutbound, Net, Sockets};
use crate::sys::random::HostEntropy;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    /// Waiting for its turn (and for the hosts' names).
    Queued,
    /// gix lists the remote's refs.
    Resolving,
    /// Look in the cache, else clone.
    Lookup,
    /// gix clones.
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
        crate::klog!("git: {} at {}: {why}", self.url, self.rev);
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

/// gix's run: what it does, and its argv.
enum Run {
    Refs(&'static Checkout),
    Clone(&'static Checkout),
}

/// A kernel's git checkouts and their fetcher (see the [module docs](self)).
pub struct Git {
    cache: &'static Cache,
    net: &'static Net,
    root: &'static Ram,
    fds: &'static Fds,
    sockets: &'static Sockets,
    gix: &'static Program,
    checkouts: RefCell<Vec<&'static Checkout>>,
    running: RefCell<Option<Run>>,
}

/// Holds gix until a run starts it.
struct Held;

impl StartSignal for Held {
    fn add_waiting(&self, _program: &'static Program) {}
}

impl Git {
    /// Checkouts with trees in `cache`, fetched over `net` by a program
    /// named `git`, with real randomness for TLS (`entropy`:
    /// `purebin::host_entropy!()`, written in the harness). Lives for the
    /// rest of the run.
    pub fn new(k: &mut Kernel, cache: &'static Cache, net: &'static Net, entropy: &'static HostEntropy) -> &'static Git {
        let root = Ram::new();
        root.dir("/root").dir("/tmp").dir("/out");
        // rustls reads the system's CA bundle.
        root.file("/etc/ssl/certs/ca-certificates.crt", include_bytes!("../../../tools/gix/cacert.pem"));
        // `gix remote refs` needs a repository: an empty one.
        root.dir("/empty/.git/objects").dir("/empty/.git/refs");
        root.file("/empty/.git/HEAD", b"ref: refs/heads/main\n");
        root.file("/empty/.git/config", b"[core]\n\trepositoryformatversion = 0\n\tbare = false\n");
        let p = k.program(crate::include_aligned!("../../../tools/gix/gix"), &["gix"]);
        p.named("git");
        p.env(&["HOME=/root", "GIT_CONFIG_NOSYSTEM=1"]);
        let fds = Fds::new();
        let files = Files::new(fds, root);
        let sockets = Sockets::new(net, fds);
        let entropy = crate::sys::random::Entropy::open(entropy);
        let poll = crate::sys::poll::Poll::new(fds);
        use crate::sys;
        crate::syscalls!(p, {
            // Memory, threads (a progress thread; tokio's for HTTP), time.
            SET_TID_ADDRESS   => sys::process::set_tid_address,
            MMAP              => fds.mmap(), // pack files are mapped
            MUNMAP            => sys::mem::munmap,
            MREMAP            => sys::mem::mremap_copy,
            MPROTECT          => sys::ignore,
            MADVISE           => sys::ignore,
            BRK               => sys::mem::brk,
            RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
            RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,
            SIGALTSTACK       => sys::signal::sigaltstack_ignore,
            CLONE             => sys::thread::clone,
            FUTEX             => sys::thread::futex,
            EXIT              => sys::thread::exit_thread,
            GETTID            => sys::thread::gettid,
            SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
            PRCTL             => sys::ignore, // thread names
            CLOCK_GETTIME     => sys::time::clock_gettime_host,
            CLOCK_NANOSLEEP   => sys::thread::clock_nanosleep,
            GETRANDOM         => entropy.getrandom(),
            GETEUID           => sys::process::getuid_root,
            GETPID            => sys::process::getpid,
            IOCTL             => sys::console::ioctl_not_a_tty,
            // Files: the repository, its config, the CA bundle.
            OPENAT            => files.openat(),
            NEWFSTATAT        => files.newfstatat(),
            MKDIRAT           => files.mkdirat(),
            UNLINKAT          => files.unlinkat(),
            RENAMEAT          => files.renameat(),
            SYMLINKAT         => files.symlinkat(),
            READLINKAT        => files.readlinkat(),
            GETCWD            => sys::fs::getcwd,
            READ              => fds.read(),
            WRITE             => fds.write(),
            WRITEV            => fds.writev(),
            LSEEK             => fds.lseek(),
            CLOSE             => fds.close(),
            FCNTL             => fds.fcntl(),
            FSTAT             => fds.fstat(),
            FCHMOD            => fds.fchown_fchmod_ignore(), // modes aren't kept
            GETDENTS64        => fds.getdents64(),
            // HTTPS to the allowed hosts (names from /etc/hosts).
            SOCKET            => sockets.socket(),
            CONNECT           => sockets.connect(),
            RECVFROM          => sockets.recvfrom(),
            SETSOCKOPT        => sockets.setsockopt(),
            GETSOCKOPT        => sockets.getsockopt(),
            GETSOCKNAME       => sockets.getsockname(),
            GETPEERNAME       => sockets.getpeername(),
            EPOLL_CREATE1     => poll.epoll_create1(),
            EPOLL_CTL         => poll.epoll_ctl(),
            EPOLL_PWAIT       => poll.epoll_pwait(),
            EVENTFD2          => poll.eventfd2(),
            PPOLL             => poll.ppoll(),
            EXIT_GROUP        => sys::process::exit,
        });
        p.start_after(&Held);
        let git: &'static Git = Box::leak(Box::new(Git {
            cache,
            net,
            root,
            fds,
            sockets,
            gix: p,
            checkouts: RefCell::default(),
            running: RefCell::new(None),
        }));
        crate::kernel::register_subsystem(git);
        git
    }

    /// gix may connect to `dest` (and to nothing else outside).
    pub fn allow(&self, dest: &'static HostOutbound) -> &Self {
        self.sockets.allow_outbound(dest);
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

    /// Starts gix with `argv`, its stdout into `/out/stdout`.
    fn start(&self, argv: Vec<String>, run: Run) {
        let argv: Vec<&'static str> = argv.iter().map(|a| leak_str(a.as_bytes())).collect();
        self.root.file("/etc/hosts", leak(self.net.hosts_file()));
        self.root.file("/out/stdout", b"");
        let node = self.root.lookup(b"out/stdout").expect("git: /out/stdout");
        let file = self.root.open(node, Access { read: false, write: true }).expect("git: /out/stdout");
        self.fds.stdout(Open::new(file, O_WRONLY));
        self.gix.set_argv(Box::leak(argv.into_boxed_slice()));
        *self.running.borrow_mut() = Some(run);
        if self.gix.is_waiting() { self.gix.start() } else { self.gix.restart() }
    }

    /// What gix wrote to its stdout.
    fn stdout(&self) -> String {
        let data = self.root.lookup(b"out/stdout").ok().and_then(|n| self.root.contents(n)).unwrap_or(b"");
        String::from_utf8_lossy(data).into_owned()
    }

    /// `rev`'s commit in `gix remote refs` output: lines `<id> <ref>`,
    /// then for a tag possibly `object:<commit>` (what it points to).
    fn resolve(refs: &str, rev: &str) -> Option<String> {
        let wanted = [String::from(rev), format!("refs/heads/{rev}"), format!("refs/tags/{rev}")];
        for want in &wanted {
            for line in refs.lines() {
                let mut fields = line.split_ascii_whitespace();
                let (Some(id), Some(name)) = (fields.next(), fields.next()) else { continue };
                if name != want {
                    continue;
                }
                let peeled = fields.find_map(|f| f.strip_prefix("object:"));
                return Some(String::from(peeled.unwrap_or(id)));
            }
        }
        None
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
        let dir = format!("repo{}", c.n);
        let head = self.root.lookup(format!("{dir}/.git/HEAD").as_bytes()).ok().and_then(|n| self.root.contents(n)).unwrap_or(b"");
        if head.trim_ascii() != commit.as_bytes() {
            return Err(format!("the clone's HEAD is {:?}, not {commit}", String::from_utf8_lossy(head.trim_ascii())));
        }
        let tree = Ram::new();
        let mut todo = alloc::vec![dir.clone().into_bytes()];
        while let Some(at) = todo.pop() {
            let node = self.root.lookup(&at).map_err(|e| format!("{}: {e:?}", String::from_utf8_lossy(&at)))?;
            for (name, child) in self.root.children(node) {
                if at == dir.as_bytes() && name == b".git" {
                    continue;
                }
                let path = [&at[..], b"/", &name[..]].concat();
                let rel = leak_str(&path[dir.len()..]); // "/..." inside the tree
                match self.root.stat(child).mode & 0o170000 {
                    S_IFDIR => {
                        tree.dir(rel);
                        todo.push(path);
                    }
                    S_IFLNK => {
                        tree.symlink(rel, leak_str(self.root.readlink(child).unwrap_or(b"")));
                    }
                    // The clone isn't touched again: its bytes stay.
                    _ => {
                        tree.file(rel, self.root.contents(child).unwrap_or(b""));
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
                if !self.net.outbound_resolved() {
                    return false;
                }
                crate::klog!("git: resolving {} at {}", c.url, c.rev);
                self.start(["gix", "-r", "/empty", "remote", "-n", c.url, "refs"].map(String::from).into(), Run::Refs(c));
                c.phase.set(Phase::Resolving);
                true
            }
            Phase::Lookup => {
                let commit = c.commit().expect("git: a commit");
                if let Some(tree) = self.from_cache(&commit) {
                    crate::klog!("git: {} at {} ({commit}) from the cache", c.url, c.rev);
                    c.finish(tree);
                    return true;
                }
                if !self.net.outbound_resolved() {
                    return false;
                }
                crate::klog!("git: cloning {} at {commit}", c.url);
                let dir = format!("/repo{}", c.n);
                self.start(["gix", "clone", "--depth", "1", "--revision", &commit, c.url, &dir].map(String::from).into(), Run::Clone(c));
                c.phase.set(Phase::Cloning);
                true
            }
            Phase::Resolving | Phase::Cloning | Phase::Done | Phase::Failed => false,
        }
    }

    /// gix exited with `status` after `run`.
    fn finished(&self, run: Run, status: u32) {
        match run {
            Run::Refs(c) => {
                if status != 0 {
                    return c.fail(&format!("listing the remote's refs failed (exit {status})"));
                }
                match Self::resolve(&self.stdout(), c.rev) {
                    Some(commit) => {
                        crate::klog!("git: {} at {} is {commit}", c.url, c.rev);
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
                            crate::klog!("git: storing {commit} in the cache failed: errno {}", e.0);
                        }
                        crate::klog!("git: {} at {commit} checked out", c.url);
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
            let Some(status) = self.gix.exit_status() else { return false };
            let run = self.running.borrow_mut().take().unwrap();
            self.finished(run, status);
            return true;
        }
        // One at a time: the first checkout that isn't done.
        let next = self.checkouts.borrow().iter().copied().find(|c| !matches!(c.phase.get(), Phase::Done | Phase::Failed));
        next.is_some_and(|c| self.step(c))
    }

    fn keeps_alive(&self) -> bool {
        // Waiting for the hosts' names (DNS) or for gix.
        self.checkouts.borrow().iter().any(|c| !matches!(c.phase.get(), Phase::Done | Phase::Failed))
    }
}
