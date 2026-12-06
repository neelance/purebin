//! Kernel that checks processes made at run time don't leak: `spawner`
//! starts itself as a child 100 times (posix_spawn, wait4), and the
//! kernel's memory (heap bytes in use, RAM pages in use) must be the same
//! after the 100th as after the 10th. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use core::cell::Cell;

use purebin_machine::syscall::Errno;
use purebin_machine::{Kernel, println};

purebin_machine::entry!(setup);

/// Heap bytes and RAM bytes in use.
fn in_use() -> (usize, usize) {
    (
        purebin_machine::heap::stats().in_use,
        purebin_machine::mmu::RAM_SIZE - purebin_machine::mmu::free_memory(),
    )
}

fn setup(k: &mut Kernel) {
    let procs = purebin_posix::spawn::Processes::new();
    let elf = purebin_machine::include_aligned!("../bin/spawner");
    let child = procs.program(k, "child", elf, |p, _fds, _files| {
        purebin_posix::process::startup(p);
    });
    // sync(): after the 10th child, then after the 100th.
    let first: &'static Cell<Option<(usize, usize)>> =
        alloc::boxed::Box::leak(alloc::boxed::Box::new(Cell::new(None)));
    let measure = move |_ctx: &mut purebin_machine::syscall::Ctx<'_>,
                        _args: [u64; 6]|
          -> purebin_machine::syscall::SysResult {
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
    procs.process(
        parent,
        purebin_posix::fs::Tree::empty(),
        move |p, fds, _files| {
            purebin_posix::process::startup(p);
            purebin_posix::mem::heap(p);
            purebin_posix::fd::io(p, fds);
            purebin_machine::syscalls!(p, {
                RT_SIGPROCMASK => purebin_posix::signal::rt_sigprocmask_ignore,
                PIPE2          => fds.pipe2(),
                DUP3           => fds.dup3(),
                FCNTL          => fds.fcntl(),
                CLONE          => procs.clone(),
                EXECVE         => procs.execve(),
                WAIT4          => procs.wait4(),
                SYNC           => measure,
            });
        },
    );
    procs.on_exec(parent.program(), move |e| match e.path() {
        "/bin/spawner" => e.run(child),
        _ => e.refuse(Errno::ENOENT),
    });
    k.exit_code(parent);
}
