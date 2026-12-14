//! Kernel that checks processes made at run time don't leak: `spawner`
//! starts itself as a child 100 times (posix_spawn, wait4), and the
//! kernel's memory (heap bytes in use, RAM pages in use) must be the same
//! after the 100th as after the 10th. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use core::cell::Cell;

use purebin_machine::syscall::{Ctx, Errno, SysResult};
use purebin_machine::{Failure, Kernel, heap, mmu, println};
use purebin_posix::fs::Tree;
use purebin_posix::spawn::Processes;
use purebin_posix::{fd, mem, process, signal};

purebin_machine::entry!(setup);

/// Heap bytes and RAM bytes in use.
fn in_use() -> (usize, usize) {
    (heap::stats().in_use, mmu::RAM_SIZE - mmu::free_memory())
}

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let procs = Processes::new();
    let elf = purebin_machine::include_aligned!("../bin/spawner");
    let child = procs.program(k, "child", elf, |p, _fds, _files| {
        process::startup(p);
    });
    // sync(): after the 10th child, then after the 100th.
    let first: &'static Cell<Option<(usize, usize)>> = Box::leak(Box::new(Cell::new(None)));
    let measure = move |_ctx: &mut Ctx<'_>, _args: [u64; 6]| -> SysResult {
        let now = in_use();
        match first.get() {
            None => first.set(Some(now)),
            Some((heap, ram)) => {
                println!(
                    "90 more children: the heap grew by {} bytes, RAM by {} bytes",
                    now.0 as isize - heap as isize,
                    now.1 as isize - ram as isize
                );
            }
        }
        Ok(0)
    };
    let parent = k.process(elf, &["spawner"]);
    procs.process(parent, Tree::empty(), move |p, fds, _files| {
        process::startup(p);
        mem::heap(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            RT_SIGPROCMASK => signal::rt_sigprocmask_ignore,
            PIPE2          => fds.pipe2(),
            DUP3           => fds.dup3(),
            FCNTL          => fds.fcntl(),
            CLONE          => procs.clone(),
            EXECVE         => procs.execve(),
            WAIT4          => procs.wait4(),
            SYNC           => measure,
        });
    });
    procs.on_exec(parent.program(), move |e| match e.path() {
        "/bin/spawner" => e.run(child),
        _ => e.refuse(Errno::ENOENT),
    });
    parent
}
