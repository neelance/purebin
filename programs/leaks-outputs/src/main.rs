//! Kernel that checks trees don't leak: `writer`, a tool's run, writes
//! 20 KiB to `/out` (its output, a tree) and is executed 100 times, with
//! `/in`, a source the harness changes before each execution. The
//! kernel's memory (heap bytes, RAM in use) after the 100th execution
//! must equal that after the 10th: each new tree replaces the last, whose
//! bytes go, and each view of a tree shown goes once the next one is. See
//! NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use core::cell::Cell;

use purebin_machine::{Kernel, println};
use purebin_posix::fs::{Source, Var};
use purebin_posix::run::Tool;

purebin_machine::entry!(setup);

/// Heap bytes and RAM bytes in use.
fn in_use() -> (usize, usize) {
    (purebin_machine::heap::stats().in_use, purebin_machine::mmu::RAM_SIZE - purebin_machine::mmu::free_memory())
}

fn setup(k: &mut Kernel) {
    // An input that changes before every execution: the run's view of it
    // and the latest one are replaced each time.
    let input = Source::new();
    input.file("/n", b"even");
    let writer = Tool::new(k, "writer", purebin_machine::include_aligned!("../bin/writer"), &["/in"], |p, fds, files| {
        purebin_machine::syscalls!(p, {
            SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
            OPENAT          => files.openat(),
            READ            => fds.read(),
            WRITE           => fds.write(),
            CLOSE           => fds.close(),
            SYMLINKAT       => files.symlinkat(),
            EXIT_GROUP      => purebin_posix::process::exit,
        });
    });
    let run = writer.run(&["writer"], &[input.into()]);
    let out = run.output().at("/out");
    let first: &'static Cell<(usize, usize)> = alloc::boxed::Box::leak(alloc::boxed::Box::new(Cell::new((0, 0))));
    k.exit_code(purebin_posix::evaluate(purebin_timeline::steps(run, 100, move |n, _| {
        let size = out.tree().read("/data").map_or(0, |d| d.len());
        let link = match out.tree().get("/link") {
            Some(purebin_posix::fs::Item::Link(t)) => alloc::string::String::from_utf8_lossy(&t).into_owned(),
            _ => alloc::string::String::from("(none)"),
        };
        match n {
            9 => first.set(in_use()),
            99 => {
                let (heap, ram) = first.get();
                let now = in_use();
                println!("90 more executions (/data: {size} bytes, /link -> {link}): the heap grew by {} bytes, RAM by {} bytes", now.0 as isize - heap as isize, now.1 as isize - ram as isize);
                return;
            }
            _ => {}
        }
        // A new value: the run reads it, so it's executed again.
        input.file("/n", if n % 2 == 0 { b"odd" } else { b"even" });
    })));
}
