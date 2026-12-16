//! Node.js for Linux (aarch64 and x86_64) from nixpkgs (`nodejs-slim_22`, `_24` and
//! `_26`, each with its npm: [`V22`], [`V24`], [`V26`]). It's fetched from
//! the Nix binary cache the first time (`purebin_fetch::nix`, checked by
//! signature and hash) and from the action cache after that. npm gets a
//! registry: registry.npmjs.org, mirrored by the kernel
//! ([`Node::npm_tool`]).
//!
//! ```ignore
//! let net = purebin_net::Net::new();
//! let downloads = purebin_fetch::download::Downloads::new(k, purebin_cache::open(k, net, purebin_cache::host_cache!()), net);
//! let node = purebin_node::Node::v26(downloads);
//! // Node as a tool, the store (Node, its loader and libraries) mounted
//! // at /nix/store.
//! let run = node.tool(k).run(&["-e", "console.log(6 * 7)"]);
//! // npm: a tool with its project at /app, its packages from a mirror.
//! let npm = node.npm_tool(k, None).mount("/app", app);
//! let deps = npm.install(&["--prefix", "/app"]); // npm ci
//! ```
//!
//! All three come from one nixpkgs evaluation (Hydra eval 1831804 of
//! `nixpkgs:unstable`), so they share glibc and most libraries. Another
//! version is two more store paths (a [`Version`]).
//!
//! The binary names its loader and libraries (glibc, libstdc++, ICU,
//! OpenSSL, ...) by store path, so the store mounted at `/nix/store` is all
//! it needs. For its own path it falls back to `argv[0]`: there is no
//! `/proc/self/exe` for its `readlinkat`.

#![no_std]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use purebin_fetch::download::Downloads;
use purebin_fetch::mirror::Mirror;
use purebin_fetch::nix::{Closure, Nix};
use purebin_machine::{Kernel, Process};
use purebin_net::{Net, Sockets};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree, Var};
use purebin_posix::poll::Poll;
use purebin_posix::{fs, mem, process, random, signal, thread, time};
use purebin_run::{In, Run, Tool};

/// A Node version: its store paths in nixpkgs.
pub struct Version {
    /// The Node store path (`bin/node`).
    pub node: &'static str,
    /// Its npm output (`lib/node_modules/npm`).
    pub npm: &'static str,
}

/// nixpkgs' nodejs-slim_22 (22.24.0), from Hydra evaluation 1832688 of `nixpkgs:unstable`.
pub const V22: Version = Version {
    node: purebin_fetch::pin!(aarch64: "/nix/store/flr2rb25l4scavj2srrbvgnhd6lv6c6j-nodejs-slim-22.24.0", x86_64: "/nix/store/jzi93vy0lnh9k231mz42fp8y24h4xvvk-nodejs-slim-22.24.0"),
    npm: purebin_fetch::pin!(aarch64: "/nix/store/bqbvn130bzh60nf36bwccdzwsh9rihgh-nodejs-slim-22.24.0-npm", x86_64: "/nix/store/jihhns27m5yz7cma1q88xn9hffyf9yqb-nodejs-slim-22.24.0-npm"),
};

/// nixpkgs' nodejs-slim_24 (24.22.3), from Hydra evaluation 1832688 of `nixpkgs:unstable`.
pub const V24: Version = Version {
    node: purebin_fetch::pin!(aarch64: "/nix/store/k7x9zjfswh8wl545sysks71sglgr3d9x-nodejs-slim-24.22.3", x86_64: "/nix/store/c3whhi07xzraxd4xz0q9ac8f0krcnda1-nodejs-slim-24.22.3"),
    npm: purebin_fetch::pin!(aarch64: "/nix/store/g63fiq0z9fdn2q5gy0n3cn5q0yqmjfcd-nodejs-slim-24.22.3-npm", x86_64: "/nix/store/64xc55msgy0hkw8i7dkwrhd356vnm6q9-nodejs-slim-24.22.3-npm"),
};

/// nixpkgs' nodejs-slim_26 (26.14.0), from Hydra evaluation 1832688 of `nixpkgs:unstable`.
pub const V26: Version = Version {
    node: purebin_fetch::pin!(aarch64: "/nix/store/zpmj3x4nl9z1m9vn00x3rzcrkf9z62vm-nodejs-slim-26.14.0", x86_64: "/nix/store/ahzckf6rwla5rq7530vhbikdxrgfj0h6-nodejs-slim-26.14.0"),
    npm: purebin_fetch::pin!(aarch64: "/nix/store/iaac79c2rfbw2jh8blhmv5g76nyscxpw-nodejs-slim-26.14.0-npm", x86_64: "/nix/store/lhlka1xrgbi0dic8kak70qmxgi0cn296-nodejs-slim-26.14.0-npm"),
};

/// Node and npm from the store.
#[derive(Clone, Copy)]
pub struct Node {
    downloads: &'static Downloads,
    nix: &'static Nix,
    node: &'static Closure,
    npm: &'static Closure,
}

impl Node {
    /// Node 22 ([`V22`]).
    pub fn v22(downloads: &'static Downloads) -> Node {
        Self::download(downloads, &V22)
    }

    /// Node 24 ([`V24`]).
    pub fn v24(downloads: &'static Downloads) -> Node {
        Self::download(downloads, &V24)
    }

    /// Node 26 ([`V26`]).
    pub fn v26(downloads: &'static Downloads) -> Node {
        Self::download(downloads, &V26)
    }

    /// `version`'s Node and npm store paths from `downloads`, which may
    /// then reach cache.nixos.org.
    pub fn download(downloads: &'static Downloads, version: &'static Version) -> Node {
        let nix = downloads.nix();
        Node {
            downloads,
            nix,
            node: nix.closure(version.node),
            npm: nix.closure(version.npm),
        }
    }

    /// Node's and npm's store paths as one variable, mounted at
    /// `/nix/store` by [`tool`](Self::tool).
    pub fn store(&self) -> &'static dyn Var {
        self.nix.store_of(&[self.node, self.npm])
    }

    /// Node as a tool: the store ([`store`](Self::store)) mounted at
    /// `/nix/store`, and a root with `/root` (its `HOME`) and `/tmp`. A
    /// harness mounts its scripts and files on it (written over in each
    /// execution's layer) and adds its syscall lines
    /// ([`Tool::setup`]: sockets in a `Net`, say).
    ///
    /// Its syscall table has what Node itself needs: the dynamic loader,
    /// memory, glibc's startup and threads, clocks, who it is, its script
    /// and modules, libuv's event loop and stdio, nothing outside the
    /// kernel.
    pub fn tool(&self, k: &mut Kernel) -> &'static Tool {
        Tool::new(k, self.binary(), Node::syscalls)
            .mount("/", Tree::empty().dir("/root").dir("/tmp"))
            .mount_read_only("/nix/store", self.store())
            .env(&["HOME=/root", "PATH=/usr/bin"])
            .names_runs(Node::script_name)
    }

    /// A name for a run of Node, from its arguments (`node`, Node's
    /// options, the script, its arguments): the script's file name
    /// (`patch-typings` for `src/tools/patch-typings.ts`), or for a
    /// package's generic entry point (`index`, `cli`, `main`,
    /// `bin`, `<package>-cli`) the package and the subcommand after it (`npm ci`,
    /// `wrangler types`); `node` for code given with `-e`. What [`tool`](Self::tool)s name their
    /// runs by, unless the harness names them ([`Tool::named`]).
    pub fn script_name(argv: &[String]) -> String {
        let mut args = argv.iter().skip(1).peekable();
        while let Some(option) = args.next_if(|a| a.starts_with('-')) {
            if ["-e", "--eval", "-p", "--print"].contains(&option.as_str()) {
                return String::from("node");
            }
        }
        let Some(script) = args.next() else {
            return String::from("node");
        };
        let file = script.rsplit('/').next().unwrap_or(script);
        let file = [".ts", ".mjs", ".cjs", ".js"]
            .iter()
            .find_map(|ext| file.strip_suffix(ext))
            .unwrap_or(file);
        let package = script.rsplit_once("node_modules/").map(|(_, path)| {
            let mut parts = path.splitn(3, '/');
            let first = parts.next().unwrap_or(path);
            match parts.next() {
                Some(second) if first.starts_with('@') => &path[..first.len() + 1 + second.len()],
                _ => first,
            }
        });
        let generic = |package: &str| {
            ["index", "cli", "main", "bin"].contains(&file)
                || file.strip_suffix("-cli") == Some(package.rsplit('/').next().unwrap_or(package))
        };
        match package {
            Some(package) if generic(package) => match args.next() {
                Some(sub)
                    if sub.starts_with(|c: char| c.is_ascii_lowercase())
                        && sub.chars().all(|c| c.is_ascii_lowercase() || c == '-') =>
                {
                    format!("{package} {sub}")
                }
                _ => String::from(package),
            },
            _ => String::from(file),
        }
    }

    /// Where Node's binary is in a tool's files: its store path. A child
    /// process of Node that starts Node (`node --test`, `child_process.fork`)
    /// execs this path (`process.execPath`).
    pub fn binary(&self) -> &'static str {
        self.node.file("bin/node")
    }

    /// Registers on `p` what Node itself needs ([`tool`](Self::tool)'s
    /// table): for a program of Node's child processes that start Node
    /// again (`Processes::program_at` with [`binary`](Self::binary)).
    pub fn syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files) {
        // Nothing here reaches outside the kernel but the clock and
        // randomness: there are no sockets, and the files are what
        // `files` has mounted.
        let poll = Poll::new(fds);
        // The dynamic loader: open, read and map each library.
        fs::glibc(p, fds, files);
        purebin_machine::syscalls!(p, {
            // MADV_DONTNEED frees pages (zero again); shortcut: guard pages
            // (MADV_GUARD_INSTALL) and other hints do nothing.
            MADVISE         => mem::madvise,
            // glibc's realloc of a large block (npm on a big project):
            // a new region, the contents copied.
            MREMAP          => mem::mremap_copy,

            // glibc's startup and threads (V8's platform workers, libuv's pool).
            GETRANDOM       => random::getrandom,
            CLONE3          => thread::clone3,
            FUTEX           => thread::futex,
            EXIT            => thread::exit_thread,
            GETTID          => thread::gettid,
            GETPID          => process::getpid,
            // How its threads are scheduled (glibc's pthread_getschedparam).
            SCHED_GETPARAM  => process::sched_getparam_other,
            SCHED_GETSCHEDULER => process::sched_getscheduler_other,
            SCHED_YIELD     => thread::sched_yield, // V8's threads, waiting
            // A thread sleeping a moment (glibc's nanosleep), which npm's
            // node does only now and then, when its threads meet just so.
            CLOCK_NANOSLEEP => thread::clock_nanosleep,
            // Shortcut: thread names (pthread_setname_np) aren't kept.
            PRCTL           => purebin_posix::ignore,
            // Its handlers kept: libuv learns that a child ended from
            // SIGCHLD, the one signal the kernel raises.
            RT_SIGACTION    => signal::rt_sigaction,
            RT_SIGRETURN    => signal::rt_sigreturn,
            RT_SIGPROCMASK  => signal::rt_sigprocmask_ignore,

            // Clocks (libuv's hrtime, Date).
            CLOCK_GETTIME   => time::clock_gettime,
            CLOCK_GETRES    => time::clock_getres,
            GETTIMEOFDAY    => time::gettimeofday,

            // Who am I. Node trusts environment variables only without
            // privileges (no capabilities, real = effective ids). For its
            // own path it falls back to argv[0] without /proc/self/exe.
            CAPGET          => process::capget_none,
            GETUID          => process::getuid_root,
            GETEUID         => process::getuid_root,
            GETGID          => process::getuid_root,
            GETEGID         => process::getuid_root,
            READLINKAT      => files.readlinkat(),
            // Its script and the modules it requires (statx on each candidate path).
            STATX           => files.statx(),
            GETCWD          => files.getcwd(), // `/` unless its setup or a chdir moved it
            UNAME           => process::uname,
            SYSINFO         => process::sysinfo,

            // libuv's event loop: epoll, an eventfd and pipes for wake-ups;
            // without io_uring it uses epoll and its thread pool.
            EVENTFD2        => poll.eventfd2(),
            PIPE2           => fds.pipe2(),
            IO_URING_SETUP  => purebin_posix::unavailable,

            // Output: stdio checks (not a terminal, so stdout is written synchronously).
            FCNTL           => fds.fcntl(),
        });
        poll.register_epoll(p);
    }

    /// npm as a [`tool`](Self::tool), with npm's files at
    /// `/usr/lib/node_modules/npm`. A harness mounts its project on it
    /// ([`Npm::mount`]), written over in each execution's layer, and adds
    /// its syscall lines ([`Npm::setup`]: `fds.stdout_to_stderr()`, say);
    /// npm's cache and logs go to `/tmp`. Its syscall table adds what npm
    /// needs in its own files (directories, links, renames) and sockets
    /// in its registry's `Net`. Its runs are [`Npm::install`] and
    /// [`Npm::run`].
    ///
    /// Its registry is a mirror of registry.npmjs.org in a `Net` of its own
    /// ([`purebin_fetch::mirror`]), at [`NPM_REGISTRY`]. It serves package
    /// tarballs (`/-/` in the path); npm checks each against the lockfile's
    /// integrity, and the kernel caches each by URL. Without a `snapshot`,
    /// package metadata isn't served, because it changes over time: npm
    /// installs only what a complete lockfile pins (`npm ci`). With a
    /// snapshot label (`"2026-11-26"`, say), the metadata comes from a
    /// snapshot of the registry, each package's as it was when first
    /// fetched under the label
    /// ([`Mirror::snapshot`](purebin_fetch::mirror::Mirror::snapshot)). npm
    /// can then install packages the lockfile doesn't pin, at the newest
    /// version the snapshot knows (`npm install --no-save`). A new label
    /// takes a new snapshot.
    pub fn npm_tool(&self, k: &mut Kernel, snapshot: Option<&'static str>) -> Npm {
        self.downloads
            .allow(purebin_net::outbound!("registry.npmjs.org", 443));
        let net = Net::new();
        let mirror = Mirror::serve(
            self.downloads,
            net,
            4873,
            "https://registry.npmjs.org",
            |path| path.contains("/-/"),
        );
        if let Some(label) = snapshot {
            mirror.snapshot(label);
        }
        let tool = self.tool(k).mount_read_only(NPM_DIR, self.npm()).setup(move |p, fds, files| {
            Sockets::new(net, fds).register(p);
            purebin_machine::syscalls!(p, {
                // Who am I: npm asks for its groups.
                GETGROUPS         => process::getgroups_none,

                // Node's compile cache in /tmp (written with pwritev, then
                // renamed into place), process.ppid.
                MKDIRAT           => files.mkdirat(),
                PWRITEV           => fds.pwritev(),
                RENAMEAT          => files.renameat(),
                GETPPID           => process::getppid,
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
                UMASK             => process::umask,
                GETRUSAGE         => process::getrusage,
            });
        });
        Npm { tool, snapshot }
    }

    /// npm's files (`lib/node_modules/npm`), to mount read-only.
    pub fn npm(&self) -> &'static dyn Var {
        self.npm.tree("lib/node_modules/npm")
    }
}

/// Where npm finds its registry: `--registry` this.
pub const NPM_REGISTRY: &str = "http://127.0.0.1:4873/";

const NPM_DIR: &str = "/usr/lib/node_modules/npm";

/// npm as a tool ([`Node::npm_tool`]): a stage of Node's, and whether its
/// registry is a snapshot.
#[derive(Clone, Copy)]
pub struct Npm {
    pub tool: &'static Tool,
    snapshot: Option<&'static str>,
}

impl Npm {
    /// It with `input` mounted at `at` ([`Tool::mount`]): its project.
    #[must_use]
    pub fn mount(&self, at: &'static str, input: impl Into<In>) -> Npm {
        Npm {
            tool: self.tool.mount(at, input),
            ..*self
        }
    }

    /// It with `setup`'s syscall lines added ([`Tool::setup`]).
    #[must_use]
    pub fn setup(
        &self,
        setup: impl Fn(&'static Process, &'static Fds, &'static Files) + 'static,
    ) -> Npm {
        Npm {
            tool: self.tool.setup(setup),
            ..*self
        }
    }

    /// It with its runs' records keyed by `label` ([`Tool::identity`]).
    #[must_use]
    pub fn identity(&self, label: &'static str) -> Npm {
        Npm {
            tool: self.tool.identity(label),
            ..*self
        }
    }

    /// Its run of `npm <args>`. Every run gets the registry, its cache and
    /// logs under `/tmp`, and no audit, funding messages or update check
    /// (which would ask the registry for npm itself).
    pub fn run(&self, args: &[&str]) -> &'static Run {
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
        self.tool.run(&argv)
    }

    /// Its run installing `project`'s dependencies as its registry allows,
    /// then `args` (`--prefix`, say). That's `npm ci`, what the lockfile
    /// pins; or with a snapshot `npm install --no-save`, which also
    /// installs what it doesn't pin and leaves the lockfile as it is.
    pub fn install(&self, args: &[&str]) -> &'static Run {
        let mut argv: Vec<&str> = match self.snapshot {
            Some(_) => alloc::vec!["install", "--no-save"],
            None => alloc::vec!["ci"],
        };
        argv.extend_from_slice(args);
        self.run(&argv)
    }
}
