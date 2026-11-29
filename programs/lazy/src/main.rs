//! Kernel with work nobody needs: two programs whose exit codes are the
//! kernel's (merged: the first failure), a program nobody names, a map
//! whose tree nobody mounts, and a store path nobody mounts. Only the
//! two run; the map doesn't run its tool and the store path isn't
//! fetched (`purebin::kernel::Node`). See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, Node, Program, println};
use purebin_posix as sys;
use sys::fs::{Files, Ram, Source};

purebin::entry!(setup);

const HELLO: &str = "/nix/store/hwrycgha80xa6n743pfqa3s1wn4bakx7-hello-2.12.3";

fn setup(k: &mut Kernel) {
    // The goal: two programs whose exit codes make the kernel's, merged
    // (the first failure: 3), and one nobody names, which never runs.
    let hello = lua(k, "/hello.lua", include_bytes!("../files/hello.lua"));
    let fails = lua(k, "/fails.lua", include_bytes!("../files/fails.lua"));
    let _unnamed = lua(k, "/unnamed.lua", include_bytes!("../files/unnamed.lua"));

    // A map whose tree nobody mounts.
    let input = Source::new();
    input.file("/a.def", b"struct alpha\n");
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let generate = purebin_map::Tool::new(k, cache, "gen", purebin::include_aligned!("../bin/gen"), &["/"], |p, fds, files| {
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
    let _step = purebin_map::Map::new("gen", input, move |tree, g| {
        for path in purebin_map::files(tree).iter().filter(|p| p.ends_with(".def")) {
            let run = g.run(generate, &["gen", path], &[input.into()]);
            g.merge(run);
        }
    });

    // A store path nobody mounts.
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new(), purebin_posix::host_entropy!());
    downloads.allow(purebin_net::outbound!("cache.nixos.org", 443));
    let closure = downloads.nix().closure(HELLO);

    // The output: both programs' codes merged; once known, a report of
    // what ran.
    let ran = purebin::exit_code::first_failure(&[hello, fails]);
    k.exit_code(purebin_timeline::then(ran, move |_| {
        println!("map: gen ran {}x; hello's store path here: {}", generate.runs(), closure.current());
    }));
}

/// Lua running `script` (at `path`).
fn lua(k: &mut Kernel, path: &'static str, script: &'static [u8]) -> &'static Program {
    let argv: &'static [&'static str] = alloc::boxed::Box::leak(alloc::boxed::Box::new(["lua", path]));
    let p = k.program(purebin::include_aligned!("../bin/lua"), argv);
    let root = Ram::new();
    root.file(path, script);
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
    p
}
