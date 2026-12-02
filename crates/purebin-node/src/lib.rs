//! Node.js for Linux on arm64 from nixpkgs (`nodejs-slim_22`, `_24` and
//! `_26`, each with its npm: [`V22`], [`V24`], [`V26`]), fetched from the Nix binary cache
//! (`purebin_fetch::nix`, checked by signature and hash) the first time and
//! from the cache after that; and a registry for npm
//! ([`Node::npm_registry`]: registry.npmjs.org's tarballs, mirrored by the
//! kernel).
//!
//! ```ignore
//! let downloads = purebin_fetch::download::Downloads::new(k, purebin_host::cache::open(purebin_host::host_cache!()), purebin_net::Net::new());
//! let node = purebin_node::Node::v26(downloads);
//! // Node as a tool: the store (Node, its loader and libraries) its input
//! // at /nix/store; npm's files at /usr/lib/node_modules/npm.
//! let npm = Tool::at(k, "npm", node.exe(), &["/nix/store", "/usr/lib/node_modules/npm"], move |p, fds, files| {
//!     node.register(p, fds, files);                      // what Node needs
//! });
//! npm.root(node.with_exe(Tree::empty().dir("/root")));   // /proc/self/exe
//! let run = npm.run(&["node", "/usr/lib/node_modules/npm/bin/npm-cli.js", "--version"], &[node.store().into(), node.npm().into()]);
//! ```
//!
//! All three come from one nixpkgs evaluation (Hydra eval 1831804 of
//! `nixpkgs:unstable`), so they share glibc and most libraries. Another
//! version is two more store paths (a [`Version`]).
//!
//! The binary names its loader and libraries (glibc, libstdc++, ICU,
//! OpenSSL, ...) by store path: the store mounted at `/nix/store` is all
//! it needs.

#![no_std]

extern crate alloc;

use purebin_machine::Process;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::pipe::Pipes;
use purebin_posix::poll::Poll;

/// A Node version: its store paths in nixpkgs.
pub struct Version {
    /// The Node store path (`bin/node`).
    pub node: &'static str,
    /// Its npm output (`lib/node_modules/npm`).
    pub npm: &'static str,
}

/// nixpkgs' nodejs-slim_22 (22.23.5) for aarch64-linux (Hydra build 353156008).
pub const V22: Version = Version {
    node: "/nix/store/x2sfh79n6md7p73lqk45wwjrbfy96g5c-nodejs-slim-22.23.5",
    npm: "/nix/store/0viqxbdwcc3qzzdhv8h8cjrvs1p0qndh-nodejs-slim-22.23.5-npm",
};

/// nixpkgs' nodejs-slim_24 (24.22.2) for aarch64-linux (Hydra build 352428229).
pub const V24: Version = Version {
    node: "/nix/store/ycwb9dbr67z9y7wdzm73bgjs4gsq8kb6-nodejs-slim-24.22.2",
    npm: "/nix/store/mzmsjj454wk6pgc9slwdz9hqxjmavbcq-nodejs-slim-24.22.2-npm",
};

/// nixpkgs' nodejs-slim_26 (26.13.1) for aarch64-linux (Hydra build 353156010).
pub const V26: Version = Version {
    node: "/nix/store/xcc70nr4632jyd3wmhl5rh7jfq2lfmmk-nodejs-slim-26.13.1",
    npm: "/nix/store/qpn3y9jwcdjz6mvvha52nz7z0927q6gi-nodejs-slim-26.13.1-npm",
};

/// Node and npm from the store (see the [crate docs](crate)).
#[derive(Clone, Copy)]
pub struct Node {
    /// The binary by full path (`/proc/self/exe` links there: Node asks
    /// for its own path, `process.execPath`).
    exe: &'static str,
    downloads: &'static purebin_fetch::download::Downloads,
    nix: &'static purebin_fetch::nix::Nix,
    node: &'static purebin_fetch::nix::Closure,
    npm: &'static purebin_fetch::nix::Closure,
}

impl Node {
    /// Node 22 ([`V22`]): see [`download`](Self::download).
    pub fn v22(downloads: &'static purebin_fetch::download::Downloads) -> Node {
        Self::download(downloads, &V22)
    }

    /// Node 24 ([`V24`]): see [`download`](Self::download).
    pub fn v24(downloads: &'static purebin_fetch::download::Downloads) -> Node {
        Self::download(downloads, &V24)
    }

    /// Node 26 ([`V26`]): see [`download`](Self::download).
    pub fn v26(downloads: &'static purebin_fetch::download::Downloads) -> Node {
        Self::download(downloads, &V26)
    }

    /// `version`'s Node and npm store paths from `downloads`, which may
    /// then reach cache.nixos.org.
    pub fn download(downloads: &'static purebin_fetch::download::Downloads, version: &'static Version) -> Node {
        let nix = downloads.nix();
        let exe = purebin_machine::leak_str(alloc::format!("{}/bin/node", version.node).as_bytes());
        Node { exe, downloads, nix, node: nix.closure(version.node), npm: nix.closure(version.npm) }
    }

    /// `root` with `/proc/self/exe` linking to the binary (Node asks for
    /// its own path): a tool's root ([`purebin_posix::run::Tool::root`]).
    pub fn with_exe(&self, root: Tree) -> Tree {
        root.symlink("/proc/self/exe", self.exe)
    }

    /// Node's and npm's store paths, as one variable: for a tool's run,
    /// an input at `/nix/store`.
    pub fn store(&self) -> &'static dyn purebin_posix::fs::Var {
        self.nix.store_of(&[self.node, self.npm])
    }

    /// The binary, by full path: what a tool runs ([`purebin_posix::run::Tool::at`])
    /// and what `/proc/self/exe` links to (Node asks for its own path,
    /// `process.execPath`).
    pub fn exe(&self) -> &'static str {
        self.exe
    }

    /// Registers what Node itself needs of program `p`, on these
    /// instances (and its own epoll and pipes): the dynamic loader, memory, glibc's startup and threads,
    /// clocks, who it is, libuv's event loop (epoll, eventfd, pipes), and
    /// stdio. Nothing that reaches outside the kernel: randomness is
    /// deterministic, the clock starts at boot, there are no sockets, and
    /// the files are what `files` has mounted. The harness adds what its
    /// program needs beyond that (npm: directories, renames; a server:
    /// `sockets.register(p)`), one line each.
    #[track_caller]
    pub fn register(&self, p: &Process, fds: &'static Fds, files: &'static Files) {
        let (poll, pipes) = (Poll::new(fds), Pipes::new(fds));
        // The dynamic loader: open, read and map each library.
        purebin_machine::syscalls!(p, {
            BRK             => purebin_posix::mem::brk,
            MMAP            => fds.mmap(), // anonymous memory and file mappings
            OPENAT          => files.openat(),
            NEWFSTATAT      => files.newfstatat(), // the loader looks at its libraries
            READ            => fds.read(),
            FSTAT           => fds.fstat(),
            CLOSE           => fds.close(),
            FACCESSAT       => files.faccessat(),
            // Shortcut: all pages stay accessible (shared ones are copied on write).
            MPROTECT        => purebin_posix::ignore,
            MUNMAP          => purebin_posix::mem::munmap,
            // MADV_DONTNEED frees pages (zero again); shortcut: guard pages
            // (MADV_GUARD_INSTALL) and other hints do nothing.
            MADVISE         => purebin_posix::mem::madvise,

            // glibc's startup and threads (V8's platform workers, libuv's pool).
            SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
            SET_ROBUST_LIST => purebin_posix::thread::set_robust_list,
            RSEQ            => purebin_posix::thread::rseq_unavailable,
            PRLIMIT64       => purebin_posix::process::prlimit64,
            GETRANDOM       => purebin_posix::random::getrandom_deterministic,
            CLONE3          => purebin_posix::thread::clone3,
            FUTEX           => purebin_posix::thread::futex,
            EXIT            => purebin_posix::thread::exit_thread,
            GETTID          => purebin_posix::thread::gettid,
            GETPID          => purebin_posix::process::getpid,
            // How its threads are scheduled (glibc's pthread_getschedparam).
            SCHED_GETPARAM  => purebin_posix::process::sched_getparam_other,
            SCHED_GETSCHEDULER => purebin_posix::process::sched_getscheduler_other,
            SCHED_YIELD     => purebin_posix::thread::sched_yield, // V8's threads, waiting
            SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu, // how many threads to make
            // Shortcut: thread names (pthread_setname_np) aren't kept.
            PRCTL           => purebin_posix::ignore,
            RT_SIGACTION    => purebin_posix::signal::rt_sigaction_ignore,
            RT_SIGPROCMASK  => purebin_posix::signal::rt_sigprocmask_ignore,

            // Clocks (libuv's hrtime, Date).
            CLOCK_GETTIME   => purebin_posix::time::clock_gettime,
            CLOCK_GETRES    => purebin_posix::time::clock_getres,
            GETTIMEOFDAY    => purebin_posix::time::gettimeofday,

            // Who am I: environment variables are trusted only without privileges
            // (no capabilities, real = effective ids); Node's path and directory.
            CAPGET          => purebin_posix::process::capget_none,
            GETUID          => purebin_posix::process::getuid_root,
            GETEUID         => purebin_posix::process::getuid_root,
            GETGID          => purebin_posix::process::getuid_root,
            GETEGID         => purebin_posix::process::getuid_root,
            READLINKAT      => files.readlinkat(),
            GETCWD          => purebin_posix::fs::getcwd,
            UNAME           => purebin_posix::process::uname,
            SYSINFO         => purebin_posix::process::sysinfo,

            // libuv's event loop: epoll, an eventfd and pipes for wake-ups;
            // without io_uring it uses epoll and its thread pool.
            EVENTFD2        => poll.eventfd2(),
            PIPE2           => pipes.pipe2(),
            IO_URING_SETUP  => purebin_posix::unavailable,

            // Output: stdio checks (not a terminal, so stdout is written synchronously).
            FCNTL           => fds.fcntl(),
            IOCTL           => purebin_posix::console::ioctl_not_a_tty,
            WRITE           => fds.write(),
            EXIT_GROUP      => purebin_posix::process::exit,
        });
        poll.register_epoll(p);
    }

    /// npm's files (`lib/node_modules/npm`), read-only.
    pub fn npm(&self) -> &'static dyn purebin_posix::fs::Var {
        self.npm.tree("lib/node_modules/npm")
    }

    /// A mirror of registry.npmjs.org's package tarballs, in a `Net` of its
    /// own ([`purebin_fetch::mirror`]): give npm sockets in it
    /// (`purebin_net::Sockets::new(net, fds).register(npm)`) and
    /// `--registry` [`NPM_REGISTRY`]. npm fetches what the lockfile pins
    /// itself (checking each tarball's integrity); the kernel caches each
    /// by URL. Package metadata isn't served (it changes over time): npm
    /// needs a complete lockfile (`npm ci`).
    pub fn npm_registry(&self) -> &'static purebin_net::Net {
        self.registry(None)
    }

    /// As [`npm_registry`](Self::npm_registry), also serving package
    /// metadata from a snapshot of the registry labelled `label` (e.g.
    /// `"2026-11-26"`): each package's metadata as it was when first
    /// fetched under that label ([`Mirror::snapshot`](purebin_fetch::mirror::Mirror::snapshot)).
    /// npm can then install packages the lockfile doesn't pin
    /// (`npm install`), at the newest version the snapshot knows. A new
    /// label takes a new snapshot.
    pub fn npm_registry_unpinned(&self, label: &'static str) -> &'static purebin_net::Net {
        self.registry(Some(label))
    }

    fn registry(&self, snapshot: Option<&'static str>) -> &'static purebin_net::Net {
        self.downloads.allow(purebin_net::outbound!("registry.npmjs.org", 443));
        let net = purebin_net::Net::new();
        let mirror = purebin_fetch::mirror::Mirror::serve(self.downloads, net, 4873, "https://registry.npmjs.org", |path| path.contains("/-/"));
        if let Some(label) = snapshot {
            mirror.snapshot(label);
        }
        net
    }
}

/// Where npm finds [`Node::npm_registry`]: `--registry` this.
pub const NPM_REGISTRY: &str = "http://127.0.0.1:4873/";
