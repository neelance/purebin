//! Kernel for a program that reads a map's published tree while the map
//! publishes a new one: its run must see one tree. The input changes in
//! the reader's own `nanosleep`, between its two reads. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::fs::{Files, Ram, Source};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let input = Source::new();
    input.file("/a.def", b"struct alpha\n");
    input.file("/b.def", b"struct beta\n");
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let step = purebin_map::Map::new(cache, "gen", input, |tree, runs| {
        for path in purebin_map::files(tree).iter().filter(|p| p.ends_with(".def")) {
            runs.run(&["gen", path]);
        }
    });
    step.tool(k, purebin::include_aligned!("../bin/gen"), 2, |p, fds, files| {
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

    // The reader: the map's tree at /gen, from its first publish on.
    let reader = k.program(purebin::include_aligned!("../bin/reader"), &["reader"]);
    let fds = sys::fd::Fds::new(reader);
    let files = Files::new(fds, Ram::new());
    files.mount("/gen", step.reader()); // it starts after the first publish
    // While it sleeps between its two reads: both .def files change, so
    // the map runs gen again and publishes a new tree during the run.
    let sleep = move |ctx: &mut purebin::syscall::Ctx, args: [u64; 6]| {
        println!("-- a.def and b.def edited while the reader sleeps");
        input.file("/a.def", b"struct one\n");
        input.file("/b.def", b"struct two\n");
        sys::thread::nanosleep(ctx, args)
    };
    // At its exit: the map had published the new tree before then.
    let exit = move |ctx: &mut purebin::syscall::Ctx, args: [u64; 6]| {
        println!("map published {}x before the reader exited", step.publishes());
        sys::process::exit(ctx, args)
    };
    purebin::syscalls!(reader, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        OPENAT          => files.openat(),
        READ            => fds.read(),
        CLOSE           => fds.close(),
        WRITEV          => fds.writev(),
        IOCTL           => sys::console::ioctl_not_a_tty,
        NANOSLEEP       => sleep,
        EXIT_GROUP      => exit,
    });
    k.exit_code(reader);
}
