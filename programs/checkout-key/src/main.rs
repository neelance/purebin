//! Kernel for runs over a git checkout: the same tool runs over two
//! commits of one repository (one has a file the other hasn't). A commit
//! isn't part of the kernel image when it's given at boot or resolved from
//! a branch, so the cache key must hold what a run read of the tree: the second run must not be the first one's cache
//! hit. A third run over the branch master (resolved by git as of the
//! world, by default the boot time) is
//! the first one's cache hit, once its tree is there. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin_machine::{Kernel, println};
use purebin_posix::fs::Var;
use purebin_posix::run::Tool;

purebin_machine::entry!(setup);

const URL: &str = "https://github.com/octocat/Hello-World";

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    cache.use_for_runs();
    let net = purebin_net::Net::new();
    let downloads = purebin_fetch::download::Downloads::new(k, cache, net);
    let git = purebin_git::Git::new(k, downloads.nix(), net);
    git.allow(purebin_net::outbound!("github.com", 443));
    // master: README only; the `test` branch's commit adds CONTRIBUTING.md.
    let master = git.checkout(URL, "7fd1a60b01f91b314f59955a4e4d4e80d8edf11d");
    let test = git.checkout(URL, "b3cbd5bbd7e81436d2eee04537ea2b4c0cad4cdf");
    // The branch master, resolved as of the world (by default the boot
    // time: at every boot), to master's commit. The run must decide once
    // the tree is there, not before: then it's a's cache hit.
    let branch = git.checkout(URL, git.resolve(URL, "master", purebin_posix::run::world()));
    // "show" (`user/show.c`): the files of the tree at `/src` (it starts
    // once the checkout is there); its root a scratch tree.
    let show = Tool::new(k, "show", purebin_machine::include_aligned!("../bin/show"), &["/src"], c_syscalls);
    let a = show.run(&["show"], &[master.into()]);
    let b = show.run(&["show"], &[test.into()]);
    let c = show.run(&["show"], &[branch.into()]);
    // The output: the three runs' statuses (b's output read below).
    let ran = purebin_posix::graph::first_failure(&[a, b, c]);
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(ran)], move |_, _| {
        let text = b.output().tree().read("/out/result.txt");
        let text = text.as_deref().unwrap_or(b"(nothing)\n");
        println!("b's output:");
        for line in core::str::from_utf8(text).unwrap_or("?").lines() {
            println!("{line}");
        }
        for (name, x) in [("a", a), ("b", b), ("c", c)] {
            println!("{name}: ran {}x, {} cache hits", x.executions(), x.hits());
        }
    }));
}

/// What the C program here (musl, stdio) calls, of process `p`.
fn c_syscalls(p: &purebin_machine::Process, fds: &'static purebin_posix::fd::Fds, files: &'static purebin_posix::fs::Files) {
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
        SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
        IOCTL           => purebin_posix::console::ioctl_not_a_tty,
        OPENAT          => files.openat(),
        READ            => fds.read(),
        WRITEV          => fds.writev(),
        CLOSE           => fds.close(),
        MMAP            => purebin_posix::mem::mmap,
        MUNMAP          => purebin_posix::mem::munmap,
        EXIT_GROUP      => purebin_posix::process::exit,
    });
}
