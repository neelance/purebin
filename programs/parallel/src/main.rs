//! Kernel for `parallel`: threads of one process on several cores at once
//! (`purebin_machine::cores`, `mmu`'s module docs). See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_posix::{console, mem, process, signal, thread};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/parallel"),
        &["parallel"],
    );

    // Static musl.
    process::startup(p);
    mem::heap(p); // brk, mmap, munmap
    purebin_machine::syscalls!(p, {
        WRITEV         => console::writev,

        // pthread_create. Shortcut: guard pages are not enforced (all
        // pages are RWX).
        MPROTECT       => purebin_posix::ignore,
        // Shortcut: no signal is ever delivered.
        RT_SIGPROCMASK => signal::rt_sigprocmask_ignore,
        CLONE          => thread::clone,
        FUTEX          => thread::futex,
        EXIT           => thread::exit_thread,
    });
    p
}
