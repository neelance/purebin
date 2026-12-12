//! Kernel for a crash in a graph: runs of the tool `crash`
//! (`user/crash.rs`), one told to crash (a null write, killed by SIGSEGV)
//! and two not. One of those runs beside the crash, the other after it,
//! in setup's `async` block: the crash fails its run (status 139) and nothing else, and
//! the kernel's exit code is the last run's, 0. A fault ends its process,
//! never the kernel. Nor do values a program controls: a SIGSEGV handler
//! with the stack pointer near 0 (no room for its frame: killed by
//! SIGSEGV), a misaligned clear-child-tid address (not written), a
//! handler returning to a pc that isn't canonical (killed by SIGSEGV),
//! and on x86_64 such an address as the thread pointer (EPERM). Nor does
//! a binary that isn't one: a script and a truncated ELF abort their runs,
//! not to be retried (shown as 104).

#![no_std]
#![no_main]

use purebin_machine::{Kernel, println};
use purebin_posix::fs::Tree;
use purebin_posix::{mem, process, signal, thread};
use purebin_graph::{ExitCode, Node};
use purebin_run::execution::State;
use purebin_run::{Run, Tool, wait};

purebin_machine::entry!(setup);

/// 104 once `run`'s execution was aborted, not to be retried: an aborted
/// run has no status of its own.
struct Aborted(&'static Run);

impl Node for Aborted {
    fn ready(&self) -> bool {
        matches!(self.0.last_execution().state, State::Aborted(a) if !a.retry)
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.0);
    }
}

impl ExitCode for Aborted {
    fn status(&self) -> Option<u32> {
        self.ready().then_some(104)
    }
}

fn aborted(run: &'static Run) -> &'static Aborted {
    alloc::boxed::Box::leak(alloc::boxed::Box::new(Aborted(run)))
}

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let crash = Tool::new(k, "/bin/crash", &[], |p, _fds, _files| {
        process::startup(p);
        mem::heap(p);
        purebin_machine::syscalls!(p, {
            RT_SIGACTION   => signal::rt_sigaction,
            RT_SIGPROCMASK => signal::rt_sigprocmask_ignore,
            RT_SIGRETURN   => signal::rt_sigreturn,
            EXIT           => thread::exit_thread,
            CLONE          => thread::clone,
            // Shortcut: kill(_, sig) sends sig to the caller.
            KILL           => |ctx, args| {
                ctx.caller().raise(args[1] as u32);
                Ok(0)
            },
        });
    })
    .identity("crash 1")
    .files(
        "/bin",
        Tree::empty().file("/crash", purebin_machine::include_aligned!("../bin/crash")),
    );
    k.serve(wait(crash.run(&["beside"], &[])));
    let crash_elf = purebin_machine::include_aligned!("../bin/crash");
    let mut bad = |name: &'static str, bytes: &'static [u8]| {
        let path = alloc::format!("/bin/{name}");
        let path: &'static str = alloc::boxed::Box::leak(path.into_boxed_str());
        Tool::new(k, path, &[], |p, _fds, _files| process::startup(p))
            .identity(name)
            .files("/bin", Tree::empty().file(&path[4..], bytes))
    };
    let script = bad("script", b"#!/bin/sh\necho hi\n");
    // Its headers, not the segments they point to.
    let truncated = bad("truncated", &crash_elf[..256]);
    async move {
        let status = wait(crash.run(&["crash"], &[])).await;
        println!("crash: exit {status}");
        let status = wait(crash.run(&["sp0"], &[])).await;
        println!("handler with sp near 0: exit {status}");
        let status = wait(crash.run(&["ctid"], &[])).await;
        println!("misaligned clear-child-tid: exit {status}");
        let status = wait(crash.run(&["rip"], &[])).await;
        println!("handler returning to a bad pc: exit {status}");
        let status = wait(crash.run(&["spinner"], &[])).await;
        println!("exit while a thread spins: exit {status}");
        #[cfg(target_arch = "aarch64")]
        {
            let status = wait(crash.run(&["dit"], &[])).await;
            println!("DIT kept through a handler: exit {status}");
        }
        #[cfg(target_arch = "x86_64")]
        {
            let status = wait(crash.run(&["fs"], &[])).await;
            println!("arch_prctl to a bad FS base: exit {status}");
        }
        let status = wait(aborted(script.run(&[], &[]))).await;
        println!("a script as the binary: exit {status}");
        let status = wait(aborted(truncated.run(&[], &[]))).await;
        println!("a truncated ELF: exit {status}");
        let status = wait(crash.run(&[], &[])).await;
        println!("after it: exit {status}");
        status
    }
}

extern crate alloc;
