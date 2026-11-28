//! Kernel that checks trees don't leak: `writer` writes 20 KiB to `/out`,
//! an output published as a tree after each run, and runs 100 times, with
//! `/in`, a source the harness changes before each run. The kernel's
//! memory (heap bytes, RAM in use) after the 100th run must equal that
//! after the 10th: each new tree replaces the last, whose bytes go, and
//! each view of a tree shown goes once the next one is. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use core::cell::Cell;

use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::fs::{Files, Output, Publish, Ram, Source, Var};

purebin::entry!(setup);

/// Heap bytes and RAM bytes in use.
fn in_use() -> (usize, usize) {
    (purebin::heap::stats().in_use, purebin::mmu::RAM_SIZE - purebin::mmu::free_memory())
}

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/writer"), &["writer"]);
    let fds = sys::fd::Fds::new(p);
    let files = Files::new(fds, Ram::new());
    let out = Output::new(Publish::Exit);
    files.output("/out", out);
    // An input that changes before every run: the run's view of it and
    // the latest one are replaced each time.
    let input = Source::new();
    input.file("/n", b"even");
    files.mount("/in", input);
    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        OPENAT          => files.openat(),
        WRITE           => fds.write(),
        CLOSE           => fds.close(),
        SYMLINKAT       => files.symlinkat(),
        EXIT_GROUP      => sys::process::exit,
    });
    let first: &'static Cell<(usize, usize)> = alloc::boxed::Box::leak(alloc::boxed::Box::new(Cell::new((0, 0))));
    k.exit_code(purebin_timeline::steps(p, 100, move |n, _| {
        let size = out.tree().read("/data").map_or(0, |d| d.len());
        let link = match out.tree().get("/link") {
            Some(sys::fs::Item::Link(t)) => alloc::string::String::from_utf8_lossy(&t).into_owned(),
            _ => alloc::string::String::from("(none)"),
        };
        match n {
            9 => first.set(in_use()),
            99 => {
                let (heap, ram) = first.get();
                let now = in_use();
                println!("90 more runs (/data: {size} bytes, /link -> {link}): the heap grew by {} bytes, RAM by {} bytes", now.0 as isize - heap as isize, now.1 as isize - ram as isize);
                return;
            }
            _ => {}
        }
        input.file("/n", if n % 2 == 0 { b"odd" } else { b"even" });
        p.rerun();
    }));
}
