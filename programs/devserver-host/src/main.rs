//! Kernel for the dev-server scenario on a host directory: npm installs
//! the dependencies of `programs/devserver/app` and a Node server runs
//! it (see `programs/devserver/src/scenario.rs`). Edit the files there
//! while it runs: the server restarts when a file it read changes, npm
//! runs again when `package.json` or `package-lock.json` does.
//! `node_modules` stays inside the VM. The server answers on
//! http://127.0.0.1:8080/ on the Mac; the dashboard (what each program
//! read and why it restarted, the app and `node_modules` live) on
//! http://127.0.0.1:7000/. Runs until QEMU is stopped (Ctrl-C).
//!
//! Node and npm aren't embedded: the official Node build is downloaded
//! from nodejs.org (pinned by its SHA-256) by a restricted fetcher
//! program the first time; after that they come from the action cache.
//!
//! ```bash
//! cargo xtask run devserver-host --accel
//! ```

#![no_std]
#![no_main]

extern crate alloc;

#[path = "../../devserver/src/scenario.rs"]
mod scenario;

use purebin::{Kernel, Program, sys};

purebin::entry!(setup);

const NODE_URL: &str = "https://nodejs.org/dist/v26.13.1/node-v26.13.1-linux-arm64.tar.gz";
/// From nodejs.org's SHASUMS256.txt for v26.13.1.
const NODE_SHA256: &str = "80a330b35415382878df18d41afbd106ea89bfb3be0087d6608e289a14c5cc7d";

fn setup(k: &mut Kernel) {
    let cache = sys::cache::open(purebin::host_cache!());
    let net = sys::net::Net::new();

    // Node from nodejs.org: the fetcher may connect to nodejs.org:443 and
    // write to its own /out; the kernel checks the archive's SHA-256.
    let dl = sys::download::archive(cache, NODE_URL, NODE_SHA256);
    let fetcher = k.program(purebin::include_aligned!("../../../tools/fetch/bin/fetch"), &["fetch", NODE_URL, "/out/archive"]);
    fetcher.named("fetch");
    fetcher_syscalls(fetcher, dl.root(), net);
    dl.fetch_with(fetcher, net);
    let node = scenario::NodeDist {
        program: alloc::boxed::Box::leak(alloc::boxed::Box::new(move |k: &mut Kernel, argv: &'static [&'static str]| {
            let p = k.program_later(argv);
            dl.binary_for(p, "node-v26.13.1-linux-arm64/bin/node");
            p
        })),
        npm: dl.tree("node-v26.13.1-linux-arm64/lib/node_modules/npm"),
    };

    let app = sys::fs::Host::new(purebin::host_dir!("../../devserver/app"));
    let s = scenario::setup(k, app, cache, node, net);
    // http://127.0.0.1:8080/ on the Mac reaches the server.
    s.net.forward_from_host(purebin::host_port!(8080));
    // The dashboard: http://127.0.0.1:7000/ on the Mac.
    s.net.forward_from_host(purebin::host_port!(7000));
}

/// The fetcher's permissions: its files (`root`: /out, /etc/hosts), sockets
/// in `net` that may reach nodejs.org:443 and nothing else outside, the
/// host's clock (certificate dates) and real randomness (TLS keys).
fn fetcher_syscalls(p: &'static Program, root: &'static dyn sys::fs::FileSystem, net: &'static sys::net::Net) {
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    let sockets = sys::net::Sockets::new(net, fds);
    sockets.allow_outbound(purebin::outbound!("nodejs.org", 443));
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
}
