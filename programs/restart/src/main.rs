//! Kernel for restarting a program in the kernel (`Program::restart`): Lua
//! runs a script 20 times; each exit restarts it as a fresh process, and
//! memory must not grow from run to run. See NOTES.md.

#![no_std]
#![no_main]

use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, Program, SysResult, nr, println, sys};

purebin::entry!(setup);

const RUNS: usize = 20;
static RUN: AtomicUsize = AtomicUsize::new(0);
/// Free memory when run 2 ended (after the first restart).
static FREE_AFTER_FIRST: AtomicUsize = AtomicUsize::new(0);

purebin::handler! {
    /// `exit_group(status)`: restart the program until it has run [`RUNS`]
    /// times, then report whether memory was freed and end the kernel.
    fn exit_and_restart(p: &Program, _ctx, status: i32) -> SysResult {
        let run = RUN.fetch_add(1, Relaxed) + 1;
        if run == 2 {
            FREE_AFTER_FIRST.store(purebin::mmu::free_memory(), Relaxed);
        }
        if run < RUNS {
            p.restart();
            return Ok(0);
        }
        // Freed memory goes back to the free lists, so free memory at the
        // end should be (about) what it was after run 2.
        let (then, now) = (FREE_AFTER_FIRST.load(Relaxed), purebin::mmu::free_memory());
        let lost_kib = then.saturating_sub(now) >> 10;
        println!("memory kept across {} restarts: {}", RUNS - 2, if lost_kib < 256 { "yes" } else { "no" });
        sys::process::exit(_ctx, [status as u64, 0, 0, 0, 0, 0])
    }
}

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/lua"), &["lua", "/run.lua"]);

    let root = sys::fs::Ram::new();
    root.file("/run.lua", include_bytes!("../files/run.lua"));
    root.dir("/state");
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);

    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    p.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);
    p.syscall(nr::MMAP, sys::mem::mmap);
    p.syscall(nr::MREMAP, sys::mem::mremap_copy);
    // Shortcut: memory is never freed within a run (all of it is freed at
    // the restart).
    p.syscall(nr::MUNMAP, sys::ignore);
    p.syscall(nr::OPENAT, files.openat());
    p.syscall(nr::READ, fds.read());
    p.syscall(nr::READV, fds.readv());
    p.syscall(nr::WRITE, fds.write());
    p.syscall(nr::WRITEV, fds.writev());
    p.syscall(nr::LSEEK, fds.lseek());
    p.syscall(nr::CLOSE, fds.close());
    p.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    p.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    p.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    p.syscall(nr::EXIT_GROUP, move |ctx, args| exit_and_restart(p, ctx, args));
}
