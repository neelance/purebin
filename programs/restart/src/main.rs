//! Kernel for running a program again in the kernel (`Program::rerun`):
//! a C program runs 20 times, each run a fresh process, and memory must
//! not grow from run to run. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use core::cell::Cell;

use purebin::{Kernel, println};
use purebin_posix as sys;

purebin::entry!(setup);

const RUNS: usize = 20;

fn setup(k: &mut Kernel) {
    // `user/run.c`: prints its run number (its argument), allocates about
    // a megabyte.
    let p = k.program(purebin::include_aligned!("../bin/run"), &["run"]);
    let fds = sys::fd::Fds::new(p);
    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        MMAP              => sys::mem::mmap,
        MUNMAP            => sys::mem::munmap,
        WRITEV            => fds.writev(),
        IOCTL             => sys::console::ioctl_not_a_tty,
        EXIT_GROUP        => sys::process::exit,
    });
    // Each run ended: the next, told its number, until it has run RUNS
    // times; then whether memory was freed. Freed memory goes back to the
    // free lists, so free memory at the end should be (about) what it was
    // after run 2.
    let after_second: &'static Cell<usize> = alloc::boxed::Box::leak(alloc::boxed::Box::new(Cell::new(0)));
    k.exit_code(purebin_timeline::steps(p, RUNS, move |n, _| {
        let run = n + 1;
        if run == 2 {
            after_second.set(purebin::mmu::free_memory());
        }
        if run < RUNS {
            p.set_argv(&["run", &alloc::format!("{}", run + 1)]);
            p.rerun();
            return;
        }
        let lost_kib = after_second.get().saturating_sub(purebin::mmu::free_memory()) >> 10;
        println!("memory kept across {} reruns: {}", RUNS - 2, if lost_kib < 256 { "yes" } else { "no" });
    }));
}
