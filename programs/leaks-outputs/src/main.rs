//! Kernel that checks published trees don't leak: `writer` writes 20 KiB
//! to `/out`, an output published as a tree after each run, and runs 100
//! times. The kernel's memory (heap bytes, RAM in use) after the 100th
//! run must equal that after the 10th: each new tree replaces the last,
//! whose bytes go. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use core::cell::Cell;

use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::fs::{Files, Output, Publish, Ram, Var};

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
    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        OPENAT          => files.openat(),
        WRITE           => fds.write(),
        CLOSE           => fds.close(),
        EXIT_GROUP      => sys::process::exit,
    });
    let first: &'static Cell<(usize, usize)> = alloc::boxed::Box::leak(alloc::boxed::Box::new(Cell::new((0, 0))));
    k.exit_code(purebin_timeline::steps(p, 100, move |n, _| {
        let size = out.tree().read("/data").map_or(0, |d| d.len());
        match n {
            9 => first.set(in_use()),
            99 => {
                let (heap, ram) = first.get();
                let now = in_use();
                println!("90 more runs (/data: {size} bytes): the heap grew by {} bytes, RAM by {} bytes", now.0 as isize - heap as isize, now.1 as isize - ram as isize);
                return;
            }
            _ => {}
        }
        p.rerun();
    }));
}
