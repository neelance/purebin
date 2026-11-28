//! Kernel with work nobody needs: one plain program (a goal: it runs),
//! a map whose tree nobody mounts, and a store path nobody mounts. Only
//! the goal runs; the map doesn't run its tool and the store path isn't
//! fetched (`purebin::kernel::Node`). See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, Program, Node, println};
use purebin_posix as sys;
use sys::fs::{Files, Ram};

purebin::entry!(setup);

const HELLO: &str = "/nix/store/hwrycgha80xa6n743pfqa3s1wn4bakx7-hello-2.12.3";

fn setup(k: &mut Kernel) {
    // The goal: prints and exits.
    let p = k.program(purebin::include_aligned!("../bin/lua"), &["lua", "/hello.lua"]);
    let root = Ram::new();
    root.file("/hello.lua", include_bytes!("../files/hello.lua"));
    let fds = sys::fd::Fds::new(p);
    let files = Files::new(fds, root);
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

    // A map whose tree nobody mounts.
    let input = Ram::new();
    input.file("/a.def", b"struct alpha\n");
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let step = purebin_map::Map::new(cache, "gen", input, |tree, runs| {
        for path in purebin_map::files(tree).iter().filter(|p| p.ends_with(".def")) {
            runs.run(&["gen", path]);
        }
    });
    step.tool(k, purebin::include_aligned!("../bin/gen"), 1, |p, fds, files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            OPENAT          => files.openat(),
            READ            => fds.read(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            CLOSE           => fds.close(),
            MKDIRAT         => files.mkdirat(),
            IOCTL           => sys::console::ioctl_not_a_tty,
            EXIT_GROUP      => sys::process::exit,
        });
    });

    // A store path nobody mounts.
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new(), purebin_posix::host_entropy!());
    downloads.allow(purebin_net::outbound!("cache.nixos.org", 443));
    let hello = downloads.nix().closure(HELLO);

    k.once(p);
    let report: &'static Report = alloc::boxed::Box::leak(alloc::boxed::Box::new(Report { goal: p, step, hello }));
    k.when_settled(move || report.settled()); // once nothing else has anything to do
}

/// Once the goal has ended and nothing else acts: what ran.
struct Report {
    goal: &'static Program,
    step: &'static purebin_map::Map,
    hello: &'static purebin_fetch::nix::Closure,
}

impl Report {
    /// Called when the kernel is settled ([`Kernel::when_settled`]): true if it did something.
    fn settled(&self) -> bool {
        if self.goal.ended().is_none() {
            return false;
        }
        println!("map: gen ran {}x; hello's store path here: {}", self.step.runs(), self.hello.current());
        purebin::exit(0);
    }
}
