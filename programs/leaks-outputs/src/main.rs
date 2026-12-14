//! Kernel that checks trees don't leak: `writer`, a tool's run, writes
//! 20 KiB as its output and is executed 100 times, with `/in`, a source
//! the harness changes before each execution. The kernel's memory (heap
//! bytes, RAM in use) after the 100th execution must equal that after the
//! 10th: each new tree replaces the last, whose bytes go, and each view of
//! a tree shown goes once the next one is. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use core::cell::Cell;

use purebin_machine::{Failure, Kernel, heap, mmu, println};
use purebin_posix::fs::{Item, Source, Tree, Var};
use purebin_posix::{fd, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

/// Heap bytes and RAM bytes in use.
/// What the output holds: `/data`'s size and where `/link` points.
fn shown(out: &'static dyn Var) -> (usize, String) {
    let size = out.tree().read("/data").map_or(0, |d| d.len());
    let link = match out.tree().get("/link") {
        Some(Item::Link(t)) => String::from_utf8_lossy(&t).into_owned(),
        _ => String::from("(none)"),
    };
    (size, link)
}

fn in_use() -> (usize, usize) {
    (heap::stats().in_use, mmu::RAM_SIZE - mmu::free_memory())
}

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    // An input that changes before every execution, so the run's view of
    // it and the latest one are replaced each time.
    let input = Source::new();
    input.file("/n", b"even");
    let writer = Tool::new(k, "/bin/writer", |p, fds, files| {
        process::startup(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT    => files.openat(),
            SYMLINKAT => files.symlinkat(),
        });
    })
    .mount_read_only(
        "/bin",
        Tree::empty().file(
            "/writer",
            purebin_machine::include_aligned!("../bin/writer"),
        ),
    );
    let run = writer.mount("/in", input).run(&[]);
    let out = run.output();
    let first: &'static Cell<(usize, usize)> = Box::leak(Box::new(Cell::new((0, 0))));
    async move {
        for n in 0..99 {
            purebin_run::wait(run).await?;
            if n == 9 {
                // Measured with what's shown alive, as it is at the end.
                let _shown = shown(out);
                first.set(in_use());
            }
            // The run reads it, so a new value executes it again.
            input.file("/n", if n % 2 == 0 { b"odd" } else { b"even" });
        }
        let status = purebin_run::wait(run).await;
        let (size, link) = shown(out);
        let (heap, ram) = first.get();
        let now = in_use();
        println!(
            "90 more executions (/data: {size} bytes, /link -> {link}): the heap grew by {} bytes, RAM by {} bytes",
            now.0 as isize - heap as isize,
            now.1 as isize - ram as isize
        );
        status
    }
}
