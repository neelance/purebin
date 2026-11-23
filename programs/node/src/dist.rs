//! Node.js's official build for Linux on arm64, downloaded from nodejs.org
//! (pinned by its SHA-256) the first time and from the cache after that.
//! Shared by the Node kernels (`#[path]`): `node`, `npm`, `npm-install`,
//! `devserver`, `devserver-host`.
//!
//! ```ignore
//! let node = dist::Node::download(k, sys::cache::open(purebin::host_cache!()), sys::net::Net::new());
//! let p = node.program(k, &["node", "-e", "..."]);       // gets bin/node
//! files.mount("/usr/lib/node_modules/npm", node.npm());  // lib/node_modules/npm
//! ```
//!
//! The libraries Node needs from a Linux system (glibc's loader, libstdc++,
//! ...) stay embedded, from `programs/node/bin/lib` (see its NOTES.md).

use purebin::{Kernel, Program, sys};

pub const URL: &str = "https://nodejs.org/dist/v26.13.1/node-v26.13.1-linux-arm64.tar.gz";
/// From nodejs.org's SHASUMS256.txt for v26.13.1.
pub const SHA256: &str = "80a330b35415382878df18d41afbd106ea89bfb3be0087d6608e289a14c5cc7d";

/// Node's download (see the [module docs](self)).
pub struct Node {
    dl: &'static sys::download::Download,
}

impl Node {
    /// Sets up the download: a fetcher program (`download`, a Rust HTTPS
    /// client: `tools/fetch`) that runs only if the cache doesn't have
    /// Node; `net` is its network.
    pub fn download(k: &mut Kernel, cache: &'static sys::cache::Cache, net: &'static sys::net::Net) -> Node {
        let dl = sys::download::archive(cache, URL, SHA256);
        let fetcher = fetcher(k, &["fetch", URL, "/out/archive"], dl.root(), net, purebin::outbound!("nodejs.org", 443));
        fetcher.named("download");
        dl.fetch_with(fetcher, net);
        Node { dl }
    }

    /// A program running Node with `argv` (it starts once Node is there).
    pub fn program(&self, k: &mut Kernel, argv: &'static [&'static str]) -> &'static Program {
        let p = k.program_later(argv);
        self.dl.binary_for(p, "node-v26.13.1-linux-arm64/bin/node");
        p
    }

    /// npm's files (`lib/node_modules/npm`), read-only.
    #[allow(dead_code)] // not every kernel runs npm
    pub fn npm(&self) -> &'static dyn sys::fs::FileSystem {
        self.dl.tree("node-v26.13.1-linux-arm64/lib/node_modules/npm")
    }
}

/// The packages the lockfile at `path` in `fs` pins, as npm's cache
/// (`--cache`, with `--offline`), fetched from registry.npmjs.org by a
/// fetcher named `npm-download` if the cache doesn't have them. Programs
/// that use it: `p.start_after(packages)`.
#[allow(dead_code)] // not every kernel runs npm
pub fn npm_packages(
    k: &mut Kernel,
    cache: &'static sys::cache::Cache,
    net: &'static sys::net::Net,
    fs: &'static dyn sys::fs::FileSystem,
    path: &'static str,
) -> &'static sys::npm::NpmCache {
    let packages = sys::npm::NpmCache::new(cache, fs, path);
    let fetcher = fetcher(k, &["fetch", "--list", "/in/list"], packages.root(), net, purebin::outbound!("registry.npmjs.org", 443));
    fetcher.named("npm-download");
    packages.fetch_with(fetcher, net)
}

/// A fetcher (`tools/fetch`, a Rust HTTPS client) run with `argv`, and its
/// permissions: its files (`root`), sockets in `net` that may reach `dest`
/// and nothing else outside, the host's clock (certificate dates) and real
/// randomness (TLS keys).
fn fetcher(
    k: &mut Kernel,
    argv: &'static [&'static str],
    root: &'static dyn sys::fs::FileSystem,
    net: &'static sys::net::Net,
    dest: &'static sys::net::HostOutbound,
) -> &'static Program {
    let p = k.program(purebin::include_aligned!("../../../tools/fetch/bin/fetch"), argv);
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    let sockets = sys::net::Sockets::new(net, fds);
    sockets.allow_outbound(dest);
    let entropy = sys::random::Entropy::open(purebin::host_entropy!());
    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        IOCTL           => sys::console::ioctl_not_a_tty,
        RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
        MMAP            => sys::mem::mmap,
        MUNMAP          => sys::ignore,
        BRK             => sys::mem::brk,
        CLOCK_GETTIME   => sys::time::clock_gettime_host,
        GETRANDOM       => entropy.getrandom(),
        OPENAT          => files.openat(),
        CLOSE           => fds.close(),
        FCNTL           => fds.fcntl(),
        READ            => fds.read(),
        FSTAT           => fds.fstat(), // the size of /in/list
        WRITE           => fds.write(),
        WRITEV          => fds.writev(),
        SOCKET          => sockets.socket(),
        CONNECT         => sockets.connect(),
        SENDTO          => sockets.sendto(),
        RECVFROM        => sockets.recvfrom(),
        // Rust's runtime: fds 0-2 open? A signal stack, a stack guard page.
        PPOLL           => sys::console::ppoll_none_ready,
        SIGALTSTACK     => sys::signal::sigaltstack_ignore,
        MPROTECT        => sys::ignore,
        EXIT_GROUP      => sys::process::exit,
    });
    p
}
