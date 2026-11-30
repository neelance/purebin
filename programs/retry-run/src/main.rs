//! Kernel for a run whose executions the kernel aborts: the tool
//! "writer" (`programs/aborted-child`'s `bin/writer`) writes 1 MiB to
//! `/tmp/big` in a scratch root that may hold 256 KiB, so its execution
//! is aborted (out of RAM: not a result of its inputs). Its status is
//! known at once (104), and the run is executed again after a backoff
//! (the tool's: 50 ms, then 100 ms) without any input changing. The exit
//! code is the run's status once it was executed three times. See
//! NOTES.md.

#![no_std]
#![no_main]

use purebin::exit_code::ExitCode;
use purebin::kernel::Node;
use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::fs::Ram;
use sys::run::{Run, Tool};

purebin::entry!(setup);

/// `run`'s status once it was executed three times.
struct Thrice(&'static Run);

impl Node for Thrice {
    fn current(&self) -> bool {
        self.0.executions() >= 3 && self.0.status().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.0);
    }
}

impl ExitCode for Thrice {
    fn status(&self) -> Option<u32> {
        if self.current() { self.0.status() } else { None }
    }
}

fn setup(k: &mut Kernel) {
    let scratch = Ram::new();
    scratch.dir("/tmp");
    scratch.ram_limit(256 << 10); // the writer wants 1 MiB
    let tool = Tool::new(k, "writer", purebin::include_aligned!("../bin/writer"), &[], |p, fds, files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
            IOCTL           => sys::console::ioctl_not_a_tty,
            OPENAT          => files.openat(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            CLOSE           => fds.close(),
            MMAP            => sys::mem::mmap,
            MUNMAP          => sys::mem::munmap,
            BRK             => sys::mem::brk,
            EXIT_GROUP      => sys::process::exit,
        });
    });
    tool.scratch_root(scratch).retry_backoff(50, 1_000);
    let run = tool.run(&["writer"], &[]);
    let thrice: &'static Thrice = alloc::boxed::Box::leak(alloc::boxed::Box::new(Thrice(run)));
    let start = purebin::clock::uptime_ns();
    k.exit_code(purebin_timeline::then(thrice, move |status| {
        // Two waits, 50 and 100 ms: at least 150 ms in all.
        let waited = (purebin::clock::uptime_ns() - start) / 1_000_000 >= 150;
        let aborted = matches!(run.last_execution().state, sys::run::execution::State::Aborted(_));
        println!("writer: executed {}x, the last aborted: {aborted}; waited 150 ms or more: {waited}; status {status}", run.executions());
    }));
}

extern crate alloc;
