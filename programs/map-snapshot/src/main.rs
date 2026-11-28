//! Kernel for a program that reads a map's published tree while the map
//! publishes a new one: its run must see one tree. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use core::cell::Cell;

use purebin::{Kernel, Program, println};
use purebin_posix as sys;
use sys::fs::{Files, Ram};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let input = Ram::new();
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
    purebin::syscalls!(reader, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        OPENAT          => files.openat(),
        READ            => fds.read(),
        CLOSE           => fds.close(),
        WRITEV          => fds.writev(),
        IOCTL           => sys::console::ioctl_not_a_tty,
        NANOSLEEP       => sys::thread::nanosleep,
        EXIT_GROUP      => sys::process::exit,
    });

    k.exit_code(reader);
    let script: &'static Script = alloc::boxed::Box::leak(alloc::boxed::Box::new(Script { input, reader, edited: Cell::new(false) }));
    k.when_settled(move || script.settled()); // once nothing else has anything to do
}

/// Edits the input while the reader sleeps (the map runs gen again and
/// publishes), then ends the kernel once the reader is done.
struct Script {
    input: &'static Ram,
    reader: &'static Program,
    edited: Cell<bool>,
}

impl Script {
    /// Called when the kernel is settled ([`Kernel::when_settled`]): true if it did something.
    fn settled(&self) -> bool {
        if self.reader.is_waiting() {
            return false;
        }
        if self.reader.ended().is_some() {
            println!("-- done");
            purebin::exit(0);
        }
        if self.edited.replace(true) {
            return false;
        }
        println!("-- a.def and b.def edited (the map publishes again)");
        self.input.file("/a.def", b"struct one\n");
        self.input.file("/b.def", b"struct two\n");
        true
    }
}
