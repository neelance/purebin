//! Node.js for Linux on arm64 from nixpkgs (`nodejs-slim_22`, `_24` and
//! `_26`, each with its npm: [`V22`], [`V24`], [`V26`]), fetched from the Nix binary cache
//! (`purebin_fetch::nix`, checked by signature and hash) the first time and
//! from the cache after that; and npm with a registry
//! ([`Node::npm_tool`]: registry.npmjs.org, mirrored by the kernel).
//!
//! ```ignore
//! let net = purebin_net::Net::new();
//! let downloads = purebin_fetch::download::Downloads::new(k, purebin_cache::open(k, net, purebin_cache::host_cache!()), net);
//! let node = purebin_node::Node::v26(downloads);
//! // Node as a tool: the store (Node, its loader and libraries) its input
//! // at /nix/store; what Node needs.
//! let run = node.node_tool(k, &["/nix/store"], |_, _, _| {}).run(&["-e", "console.log(6 * 7)"], &[node.store().into()]);
//! // npm: a tool with its project at /app, its packages from a mirror.
//! let npm = node.npm_tool(k, None, &["/app"], |_, _, _| {});
//! let deps = npm.install(&["--prefix", "/app"], &[app.into()]); // npm ci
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

use purebin_machine::{Kernel, Process};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::poll::Poll;
use purebin_run::{In, Run, Tool};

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
    pub fn download(
        downloads: &'static purebin_fetch::download::Downloads,
        version: &'static Version,
    ) -> Node {
        let nix = downloads.nix();
        Node {
            downloads,
            nix,
            node: nix.closure(version.node),
            npm: nix.closure(version.npm),
        }
    }

    /// Node's and npm's store paths, as one variable: for a tool's run,
    /// an input at `/nix/store`.
    pub fn store(&self) -> &'static dyn purebin_posix::fs::Var {
        self.nix.store_of(&[self.node, self.npm])
    }

    /// Node as a tool with inputs at `mounts` (absolute mount points):
    /// the store (Node, its loader and libraries, [`store`](Self::store))
    /// at `/nix/store`, its scripts and files (written over in its
    /// layer). Its root has a home directory (`/root`) and `/tmp`;
    /// its environment `HOME` and `PATH`. Its syscall
    /// table: what Node itself needs (the dynamic loader, memory, glibc's
    /// startup and threads, clocks, who it is, its script and modules,
    /// libuv's event loop, stdio; nothing outside the kernel), then
    /// `setup`'s lines (e.g. sockets in a `Net`).
    pub fn node_tool(
        &self,
        k: &mut Kernel,
        mounts: &[&'static str],
        setup: impl Fn(&'static Process, &'static Fds, &'static Files) + 'static,
    ) -> &'static Tool {
        let tool = Tool::new(
            k,
            self.node.file("bin/node"),
            mounts,
            move |p, fds, files| {
                // What Node itself needs: nothing that reaches outside the
                // kernel (randomness is deterministic, the clock starts at
                // boot, there are no sockets, the files are what `files` has
                // mounted).
                let poll = Poll::new(fds);
                // The dynamic loader: open, read and map each library.
                purebin_posix::fs::glibc(p, fds, files);
                purebin_machine::syscalls!(p, {
                    // MADV_DONTNEED frees pages (zero again); shortcut: guard pages
                    // (MADV_GUARD_INSTALL) and other hints do nothing.
                    MADVISE         => purebin_posix::mem::madvise,
                    // glibc's realloc of a large block (npm on a big project):
                    // a new region, the contents copied.
                    MREMAP          => purebin_posix::mem::mremap_copy,

                    // glibc's startup and threads (V8's platform workers, libuv's pool).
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
                    // Shortcut: thread names (pthread_setname_np) aren't kept.
                    PRCTL           => purebin_posix::ignore,
                    // Its handlers kept: libuv learns that a child ended from
                    // SIGCHLD, the one signal the kernel raises.
                    RT_SIGACTION    => purebin_posix::signal::rt_sigaction,
                    RT_SIGRETURN    => purebin_posix::signal::rt_sigreturn,
                    RT_SIGPROCMASK  => purebin_posix::signal::rt_sigprocmask_ignore,

                    // Clocks (libuv's hrtime, Date).
                    CLOCK_GETTIME   => purebin_posix::time::clock_gettime,
                    CLOCK_GETRES    => purebin_posix::time::clock_getres,
                    GETTIMEOFDAY    => purebin_posix::time::gettimeofday,

                    // Who am I: environment variables are trusted only without privileges
                    // (no capabilities, real = effective ids); Node's path (no
                    // /proc/self/exe: it falls back to argv[0]) and directory.
                    CAPGET          => purebin_posix::process::capget_none,
                    GETUID          => purebin_posix::process::getuid_root,
                    GETEUID         => purebin_posix::process::getuid_root,
                    GETGID          => purebin_posix::process::getuid_root,
                    GETEGID         => purebin_posix::process::getuid_root,
                    READLINKAT      => files.readlinkat(),
                    // Its script and the modules it requires (statx on each candidate path).
                    STATX           => files.statx(),
                    GETCWD          => files.getcwd(), // `/` unless its setup or a chdir moved it
                    UNAME           => purebin_posix::process::uname,
                    SYSINFO         => purebin_posix::process::sysinfo,

                    // libuv's event loop: epoll, an eventfd and pipes for wake-ups;
                    // without io_uring it uses epoll and its thread pool.
                    EVENTFD2        => poll.eventfd2(),
                    PIPE2           => fds.pipe2(),
                    IO_URING_SETUP  => purebin_posix::unavailable,

                    // Output: stdio checks (not a terminal, so stdout is written synchronously).
                    FCNTL           => fds.fcntl(),
                });
                poll.register_epoll(p);
                setup(p, fds, files);
            },
        );
        tool.root(Tree::empty().dir("/root").dir("/tmp"))
            .env(&["HOME=/root", "PATH=/usr/bin"])
    }

    /// npm as a [`node_tool`](Self::node_tool): the store at
    /// `/nix/store`, npm's files at `/usr/lib/node_modules/npm`, then the caller's inputs at `project`
    /// (its project, written over in its layer; npm's cache and logs go to
    /// `/tmp`). Its syscall table adds what npm needs (directories, links,
    /// renames: in its own files), sockets in its registry's `Net`, then
    /// `setup`'s lines (e.g. `fds.stdout_to_stderr()`). Its runs:
    /// [`Npm::install`], [`Npm::run`]. The [`Tool`] is `npm.tool`.
    ///
    /// Its registry is a mirror of registry.npmjs.org, in a `Net` of its
    /// own ([`purebin_fetch::mirror`]), at [`NPM_REGISTRY`]: it serves
    /// package tarballs (`/-/` in the path); npm checks each against the
    /// lockfile's integrity, the kernel caches each by URL. Without a
    /// `snapshot`, package metadata isn't served (it changes over time):
    /// npm installs only what a complete lockfile pins (`npm ci`). With
    /// one, a label (e.g. `"2026-11-26"`), the metadata comes from a
    /// snapshot of the registry: each package's as it was when first
    /// fetched under the label
    /// ([`Mirror::snapshot`](purebin_fetch::mirror::Mirror::snapshot)).
    /// npm can then install packages the lockfile doesn't pin, at the
    /// newest version the snapshot knows (`npm install --no-save`). A new
    /// label takes a new snapshot.
    pub fn npm_tool(
        &self,
        k: &mut Kernel,
        snapshot: Option<&'static str>,
        project: &[&'static str],
        setup: impl Fn(&'static Process, &'static Fds, &'static Files) + 'static,
    ) -> Npm {
        self.downloads
            .allow(purebin_net::outbound!("registry.npmjs.org", 443));
        let net = purebin_net::Net::new();
        let mirror = purebin_fetch::mirror::Mirror::serve(
            self.downloads,
            net,
            4873,
            "https://registry.npmjs.org",
            |path| path.contains("/-/"),
        );
        if let Some(label) = snapshot {
            mirror.snapshot(label);
        }
        let mut mounts = alloc::vec!["/nix/store", NPM_DIR];
        mounts.extend_from_slice(project);
        let tool = self.node_tool(k, &mounts, move |p, fds, files| {
            purebin_net::Sockets::new(net, fds).register(p);
            purebin_machine::syscalls!(p, {
                // Who am I: npm asks for its groups.
                GETGROUPS         => purebin_posix::process::getgroups_none,

                // Node's compile cache in /tmp (written with pwritev, then
                // renamed into place), process.ppid.
                MKDIRAT           => files.mkdirat(),
                PWRITEV           => fds.pwritev(),
                RENAMEAT          => files.renameat(),
                GETPPID           => purebin_posix::process::getppid,
                // Bin scripts with a shebang rewritten (pwrite64 at offset 0).
                PWRITE64          => fds.pwrite64(),
                // Files written atomically (write-file-atomic): nothing to
                // flush, they're in RAM.
                FSYNC             => fds.fsync(),

                // Installing: its cache (pread64, listing directories),
                // extracting packages, linking bin scripts, removing what a
                // failed install extracted, timing and resource reports.
                GETDENTS64        => fds.getdents64(),
                PREAD64           => fds.pread64(),
                SYMLINKAT         => files.symlinkat(),
                UNLINKAT          => files.unlinkat(),
                // Shortcut: modes aren't kept (npm marks bin scripts executable).
                FCHMODAT          => files.fchownat_fchmodat_ignore(),
                FCHOWNAT          => files.fchownat_fchmodat_ignore(), // write-file-atomic, as root
                UMASK             => purebin_posix::process::umask,
                GETRUSAGE         => purebin_posix::process::getrusage,
            });
            setup(p, fds, files);
        });
        Npm {
            tool,
            node: *self,
            snapshot,
        }
    }

    /// npm's files (`lib/node_modules/npm`), read-only.
    pub fn npm(&self) -> &'static dyn purebin_posix::fs::Var {
        self.npm.tree("lib/node_modules/npm")
    }
}

/// Where npm finds its registry: `--registry` this.
pub const NPM_REGISTRY: &str = "http://127.0.0.1:4873/";

/// Where npm's files are in its tool's executions.
const NPM_DIR: &str = "/usr/lib/node_modules/npm";

/// npm as a tool ([`Node::npm_tool`]).
#[derive(Clone, Copy)]
pub struct Npm {
    pub tool: &'static Tool,
    node: Node,
    /// Its registry's snapshot label.
    snapshot: Option<&'static str>,
}

impl Npm {
    /// Its run of `npm <args>` on `project` (one input per project mount
    /// point), with the flags every run gets: the registry, its cache and logs under `/tmp`, no audit, funding messages
    /// or update check (which would ask the registry for npm itself).
    pub fn run(&self, args: &[&str], project: &[In]) -> &'static Run {
        let mut argv = alloc::vec!["/usr/lib/node_modules/npm/bin/npm-cli.js"];
        argv.extend_from_slice(args);
        argv.extend_from_slice(&[
            "--registry",
            NPM_REGISTRY,
            "--cache",
            "/tmp/npm-cache",
            "--logs-dir",
            "/tmp/npm-logs",
            "--no-audit",
            "--no-fund",
            "--no-update-notifier",
        ]);
        let mut inputs = alloc::vec![self.node.store().into(), self.node.npm().into()];
        inputs.extend_from_slice(project);
        self.tool.run(&argv, &inputs)
    }

    /// Its run installing `project`'s dependencies as its registry
    /// allows: `npm ci` (what the lockfile pins), or with a snapshot `npm
    /// install --no-save` (also what it doesn't; the lockfile isn't
    /// rewritten); then `args` (e.g. `--prefix`). See [`run`](Self::run).
    pub fn install(&self, args: &[&str], project: &[In]) -> &'static Run {
        let mut argv: alloc::vec::Vec<&str> = match self.snapshot {
            Some(_) => alloc::vec!["install", "--no-save"],
            None => alloc::vec!["ci"],
        };
        argv.extend_from_slice(args);
        self.run(&argv, project)
    }
}
