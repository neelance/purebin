//! Kernel that checks processes made at run time don't leak: `spawner`
//! starts itself as a child 100 times (posix_spawn, wait4), and the
//! kernel's memory (heap bytes in use, RAM pages in use) must be the same
//! after the 100th as after the 10th. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use core::cell::Cell;

use purebin::syscall::Errno;
use purebin::{Kernel, println};
use purebin_posix as sys;

purebin::entry!(setup);

/// Heap bytes and RAM bytes in use.
fn in_use() -> (usize, usize) {
    (purebin::heap::stats().in_use, purebin::mmu::RAM_SIZE - purebin::mmu::free_memory())
}

fn setup(k: &mut Kernel) {
    let procs = sys::spawn::Processes::new();
    let elf = purebin::include_aligned!("../bin/spawner");
    let child = procs.template(k, "child", elf, |p, _fds, _files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            EXIT_GROUP      => sys::process::exit,
        });
    });
    // sync(): after the 10th child, then after the 100th.
    let first: &'static Cell<Option<(usize, usize)>> = alloc::boxed::Box::leak(alloc::boxed::Box::new(Cell::new(None)));
    let measure = move |_ctx: &mut purebin::syscall::Ctx, _args: [u64; 6]| -> purebin::syscall::SysResult {
        let now = in_use();
        match first.get() {
            None => first.set(Some(now)),
            Some((heap, ram)) => {
                println!("90 more children: the heap grew by {} bytes, RAM by {} bytes", now.0 as isize - heap as isize, now.1 as isize - ram as isize);
            }
        }
        Ok(0)
    };
    let parent = k.program(elf, &["spawner"]);
    procs.program(parent, sys::fs::Tree::empty(), move |p, fds, _files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
            PIPE2           => sys::pipe::Pipes::new(fds).pipe2(),
            READ            => fds.read(),
            WRITE           => fds.write(),
            DUP3            => fds.dup3(),
            FCNTL           => fds.fcntl(),
            MMAP            => sys::mem::mmap,
            MUNMAP          => sys::mem::munmap,
            CLONE           => procs.clone(),
            EXECVE          => procs.execve(),
            WAIT4           => procs.wait4(),
            CLOSE           => fds.close(),
            SYNC            => measure,
            EXIT_GROUP      => sys::process::exit,
        });
    });
    procs.on_exec(parent.template(), move |e| match e.path() {
        "/bin/spawner" => e.run(child),
        _ => e.refuse(Errno::ENOENT),
    });
    k.exit_code(parent);
}
