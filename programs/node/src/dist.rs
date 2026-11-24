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
    /// Sets up the download: a fetcher program (`download`: curl) that
    /// runs only if the cache doesn't have Node; `net` is its network.
    pub fn download(k: &mut Kernel, cache: &'static sys::cache::Cache, net: &'static sys::net::Net) -> Node {
        let dl = sys::download::archive(cache, URL, SHA256);
        let fetcher = fetcher(k, &["curl", "--fail", "--silent", "--show-error", "--location", "--config", "/in/list"], dl.root(), net, purebin::outbound!("nodejs.org", 443));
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
    // At most 15 downloads at once from the registry, as npm (maxsockets).
    let argv = &["curl", "--fail", "--silent", "--show-error", "--location", "--parallel", "--parallel-max-host", "15", "--config", "/in/list"];
    let fetcher = fetcher(k, argv, packages.root(), net, purebin::outbound!("registry.npmjs.org", 443));
    fetcher.named("npm-download");
    packages.fetch_with(fetcher, net)
}

/// A fetcher (curl, `tools/curl`) run with `argv`, and its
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
    let p = k.program(purebin::include_aligned!("../../../tools/curl/curl"), argv);
    // OpenSSL would probe the CPU by trying instructions and catching
    // SIGILL (no signals here); these are the features AT_HWCAP promises:
    // NEON, AES, SHA-1, SHA-256, PMULL.
    p.env(&["OPENSSL_armcap=0x3d"]);
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    let sockets = sys::net::Sockets::new(net, fds);
    sockets.allow_outbound(dest);
    let entropy = sys::random::Entropy::open(purebin::host_entropy!());
    let poll = sys::poll::Poll::new(fds);
    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        IOCTL           => sys::console::ioctl_not_a_tty,
        RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
        MMAP            => sys::mem::mmap,
        MUNMAP          => sys::mem::munmap,
        BRK             => sys::mem::brk,
        CLOCK_GETTIME   => sys::time::clock_gettime_host,
        GETRANDOM       => entropy.getrandom(),
        OPENAT          => files.openat(),
        CLOSE           => fds.close(),
        FCNTL           => fds.fcntl(),
        READ            => fds.read(),
        WRITE           => fds.write(),
        WRITEV          => fds.writev(),
        SOCKET          => sockets.socket(),
        CONNECT         => sockets.connect(),
        SENDTO          => sockets.sendto(),
        RECVFROM        => sockets.recvfrom(),
        SETSOCKOPT      => sockets.setsockopt(),
        GETSOCKOPT      => sockets.getsockopt(), // SO_ERROR after a connect
        GETSOCKNAME     => sockets.getsockname(),
        // curl: waiting on its sockets, an eventfd to wake itself, who am I.
        PPOLL           => poll.ppoll(),
        EVENTFD2        => poll.eventfd2(),
        GETPID          => sys::process::getpid,
        UNAME           => sys::process::uname,
        GETUID          => sys::process::getuid_root,
        GETEUID         => sys::process::getuid_root,
        GETGID          => sys::process::getuid_root,
        GETEGID         => sys::process::getuid_root,
        MPROTECT        => sys::ignore,
        EXIT_GROUP      => sys::process::exit,
    });
    p
}
