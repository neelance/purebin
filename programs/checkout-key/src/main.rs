//! Kernel for a cached action over a git checkout: the same action runs
//! over two commits of one repository (one has a file the other hasn't).
//! A commit isn't part of the kernel image when it's given at boot or
//! resolved from a branch, so the action's cache key must hold what it
//! read of the tree: the second run must not be the first one's cache
//! hit. A third run over the branch master (resolved by git at boot) is
//! the first one's cache hit, once its tree is there. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, Node, println};
use purebin_host::cache::Cache;
use purebin_posix::rerun::Action;
use purebin_posix as sys;
use sys::fs::{FileSystem, Files, Output, Publish, Ram};

purebin::entry!(setup);

const URL: &str = "https://github.com/octocat/Hello-World";

/// The cached action "show" over `tree` (at `/src`: it starts once the
/// checkout is there).
fn show(k: &mut Kernel, cache: &'static Cache, name: &'static str, checkout: &'static purebin_git::Checkout) -> (&'static Action, &'static Output) {
    let p = k.program(purebin::include_aligned!("../bin/lua"), &["lua", "/script.lua"]);
    p.named(name);
    let root = Ram::new();
    root.file("/script.lua", include_bytes!("../files/show.lua"));
    let fds = sys::fd::Fds::new(p);
    let files = Files::new(fds, root);
    files.mount("/src", checkout.tree());
    let out = Output::new(Publish::Exit);
    files.output("/out", out);
    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        CLOCK_GETTIME     => sys::time::clock_gettime,
        MMAP              => sys::mem::mmap,
        MREMAP            => sys::mem::mremap_copy,
        MUNMAP            => sys::mem::munmap,
        OPENAT            => files.openat(),
        READ              => fds.read(),
        READV             => fds.readv(),
        WRITE             => fds.write(),
        WRITEV            => fds.writev(),
        LSEEK             => fds.lseek(),
        CLOSE             => fds.close(),
        RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,
        IOCTL             => sys::console::ioctl_not_a_tty,
        EXIT_GROUP        => sys::process::exit,
    });
    (cache.action("show", p, files, out), out)
}

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let net = purebin_net::Net::new();
    let downloads = purebin_fetch::download::Downloads::new(k, cache, net, purebin_posix::host_entropy!());
    downloads.allow(purebin_net::outbound!("cache.nixos.org", 443));
    let git = purebin_git::Git::new(k, purebin_fetch::nix::Nix::new(downloads), net, purebin_posix::host_entropy!());
    git.allow(purebin_net::outbound!("github.com", 443));
    // master: README only; the `test` branch's commit adds CONTRIBUTING.md.
    let master = git.checkout(URL, "7fd1a60b01f91b314f59955a4e4d4e80d8edf11d");
    let test = git.checkout(URL, "b3cbd5bbd7e81436d2eee04537ea2b4c0cad4cdf");
    // The branch master: git resolves it at every boot (to master's
    // commit). The action must decide once the tree is there, not before:
    // then it's a's cache hit.
    let branch = git.checkout(URL, "master");
    let (a, _) = show(k, cache, "a", master);
    let (b, b_out) = show(k, cache, "b", test);
    let (c, _) = show(k, cache, "c", branch);
    // The driver reads their outputs (not a mount): it demands them.
    for x in [a, b, c] {
        x.demand();
    }
    let report: &'static Report = alloc::boxed::Box::leak(alloc::boxed::Box::new(Report { a, b, c, b_out }));
    k.when_settled(move || report.settled()); // once nothing else has anything to do
}

/// Once both actions are done: what b's output says, and how each ran.
struct Report {
    a: &'static Action,
    b: &'static Action,
    c: &'static Action,
    b_out: &'static Output,
}

impl Report {
    /// Called when the kernel is settled ([`Kernel::when_settled`]): true if it did something.
    fn settled(&self) -> bool {
        if [self.a, self.b, self.c].iter().any(|x| x.runs() + x.hits() == 0) || !self.b_out.current() {
            return false;
        }
        let tree = self.b_out;
        let text = tree.lookup(b"result.txt").ok().and_then(|n| tree.contents(n)).unwrap_or(b"(nothing)\n");
        println!("b's output:");
        for line in core::str::from_utf8(text).unwrap_or("?").lines() {
            println!("{line}");
        }
        for (name, x) in [("a", self.a), ("b", self.b), ("c", self.c)] {
            println!("{name}: ran {}x, {} cache hits", x.runs(), x.hits());
        }
        purebin::exit(0);
    }
}
