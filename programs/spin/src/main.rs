//! Kernel for `spin`: two threads that wait for each other by spinning on
//! a flag without syscalls. It finishes only because the timer preempts a
//! spinning thread (`purebin_machine::irq`, `thread::preempt`). See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(purebin_machine::include_aligned!("../bin/spin"), &["spin"]);
    // Static musl C with pthreads.
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
        IOCTL           => purebin_posix::console::ioctl_not_a_tty,
        WRITEV          => purebin_posix::console::writev,
        EXIT_GROUP      => purebin_posix::process::exit,
        MMAP            => purebin_posix::mem::mmap,
        // Shortcut: guard pages are not enforced (all pages are RWX).
        MPROTECT        => purebin_posix::ignore,
        MUNMAP          => purebin_posix::mem::munmap,
        // Shortcut: no signal is ever delivered.
        RT_SIGPROCMASK  => purebin_posix::signal::rt_sigprocmask_ignore,
        CLONE           => purebin_posix::thread::clone,
        FUTEX           => purebin_posix::thread::futex,
        EXIT            => purebin_posix::thread::exit_thread,
        NANOSLEEP       => purebin_posix::thread::nanosleep,
    });
    k.exit_code(p);
}
