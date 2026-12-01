//! Kernel for restarting a program in the kernel (`Program::restart`): a C
//! program runs 20 times; each exit restarts it as a fresh process, and
//! memory must not grow from run to run. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, println};
use purebin_posix as sys;

purebin::entry!(setup);

const RUNS: usize = 20;
static RUN: AtomicUsize = AtomicUsize::new(0);
/// Free memory when run 2 ended (after the first restart).
static FREE_AFTER_FIRST: AtomicUsize = AtomicUsize::new(0);

purebin::handler! {
    /// `exit_group(status)`: restart the program until it has run [`RUNS`]
    /// times, then report whether memory was freed and end the kernel.
    fn exit_and_restart(ctx, status: i32) -> SysResult {
        let run = RUN.fetch_add(1, Relaxed) + 1;
        if run == 2 {
            FREE_AFTER_FIRST.store(purebin::mmu::free_memory(), Relaxed);
        }
        if run < RUNS {
            // The run ends with its status, then starts again, told its
            // number.
            sys::process::exit(ctx, [status as u64, 0, 0, 0, 0, 0])?;
            ctx.program().set_argv(&["run", &alloc::format!("{}", run + 1)]);
            ctx.program().restart();
            return Ok(0);
        }
        // Freed memory goes back to the free lists, so free memory at the
        // end should be (about) what it was after run 2.
        let (then, now) = (FREE_AFTER_FIRST.load(Relaxed), purebin::mmu::free_memory());
        let lost_kib = then.saturating_sub(now) >> 10;
        println!("memory kept across {} restarts: {}", RUNS - 2, if lost_kib < 256 { "yes" } else { "no" });
        sys::process::exit(ctx, [status as u64, 0, 0, 0, 0, 0])
    }
}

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
        EXIT_GROUP        => exit_and_restart,
    });
    k.exit_code(p);
}
