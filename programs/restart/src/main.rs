//! Kernel for restarting a program in the kernel (`Program::restart`): Lua
//! runs a script 20 times; each exit restarts it as a fresh process, and
//! memory must not grow from run to run. See NOTES.md.

#![no_std]
#![no_main]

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
            // The run ends with its status (so `/state` is published),
            // then starts again.
            sys::process::exit(ctx, [status as u64, 0, 0, 0, 0, 0])?;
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
    let p = k.program(purebin::include_aligned!("../bin/lua"), &["lua", "/run.lua"]);
    let root = sys::fs::Ram::new();
    root.file("/run.lua", include_bytes!("../files/run.lua"));
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, root);

    // The count: what a run leaves in /state is the next run's input
    // (each starts with a copy of the last good one).
    let state = sys::fs::Output::new(sys::fs::Publish::Exit);
    state.start_from(state);
    files.output("/state", state);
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
        EXIT_GROUP        => exit_and_restart,
    });
    k.exit_code(p);
}
