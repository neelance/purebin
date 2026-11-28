//! Kernel for `spin`: two threads that wait for each other by spinning on
//! a flag without syscalls. It finishes only because the timer preempts a
//! spinning thread (`purebin::irq`, `thread::preempt`). See NOTES.md.

#![no_std]
#![no_main]

use purebin::Kernel;
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/spin"), &["spin"]);
    // Static musl C with pthreads.
    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        IOCTL           => sys::console::ioctl_not_a_tty,
        WRITEV          => sys::console::writev,
        EXIT_GROUP      => sys::process::exit,
        MMAP            => sys::mem::mmap,
        // Shortcut: guard pages are not enforced (all pages are RWX).
        MPROTECT        => sys::ignore,
        MUNMAP          => sys::mem::munmap,
        // Shortcut: no signal is ever delivered.
        RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
        CLONE           => sys::thread::clone,
        FUTEX           => sys::thread::futex,
        EXIT            => sys::thread::exit_thread,
        NANOSLEEP       => sys::thread::nanosleep,
    });
    k.exit_code(p);
}
