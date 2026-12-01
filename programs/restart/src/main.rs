//! Kernel for running a program again and again: a C program is a tool,
//! run 20 times (each run an execution in its pooled image), and memory
//! must not grow from run to run. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use core::cell::Cell;

use alloc::vec::Vec;

use purebin::exit_code::ExitCode;
use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::run::Tool;

purebin::entry!(setup);

const RUNS: usize = 20;

fn setup(k: &mut Kernel) {
    // `user/run.c`: prints its run number (its argument), allocates about
    // a megabyte. A tool: each run an execution in its pooled image.
    let tool = Tool::new(k, "run", purebin::include_aligned!("../bin/run"), &[], |p, fds, _files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS   => sys::process::set_tid_address,
            SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
            MMAP              => sys::mem::mmap,
            MUNMAP            => sys::mem::munmap,
            WRITEV            => fds.writev(),
            IOCTL             => sys::console::ioctl_not_a_tty,
            EXIT_GROUP        => sys::process::exit,
        });
    });
    // RUNS runs, one after another, each told its number; then whether
    // memory was freed. Freed memory goes back to the free lists, so free
    // memory at the end should be (about) what it was after run 2.
    let runs: Vec<&'static dyn ExitCode> = (1..=RUNS).map(|n| tool.run(&["run", &alloc::format!("{n}")], &[]) as &'static dyn ExitCode).collect();
    let after_second: &'static Cell<usize> = alloc::boxed::Box::leak(alloc::boxed::Box::new(Cell::new(0)));
    k.exit_code(purebin_timeline::sequence(&runs, move |n, _| {
        let run = n + 1;
        if run == 2 {
            after_second.set(purebin::mmu::free_memory());
        }
        if run == RUNS {
            let lost_kib = after_second.get().saturating_sub(purebin::mmu::free_memory()) >> 10;
            println!("memory kept across {} runs: {}", RUNS - 2, if lost_kib < 256 { "yes" } else { "no" });
        }
    }));
}
