//! Kernel for `cpp-threads`: a dynamically linked C++ program (glibc,
//! libc++ linked in) using std::thread, mutexes, condition variables,
//! exceptions across threads and thread_local. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/cpp-threads"), &["cpp-threads"]);

    // Files: glibc's dynamic loader and the libraries the program needs
    // (Fedora's paths), read-only.
    let root = sys::fs::ReadOnly::new();
    root.file("/lib/ld-linux-aarch64.so.1", purebin::include_aligned!("../bin/lib/ld-linux-aarch64.so.1"));
    root.file("/lib64/libc.so.6", purebin::include_aligned!("../bin/lib/libc.so.6"));
    root.file("/lib64/libpthread.so.0", purebin::include_aligned!("../bin/lib/libpthread.so.0"));
    root.file("/lib64/libdl.so.2", purebin::include_aligned!("../bin/lib/libdl.so.2"));
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, root);

    // The dynamic loader: open, read and map each library.
    purebin::syscalls!(p, {
        BRK             => sys::mem::brk,
        MMAP            => fds.mmap(), // anonymous memory and file mappings
        OPENAT          => files.openat(),
        READ            => fds.read(),
        FSTAT           => fds.fstat(),
        CLOSE           => fds.close(),
        FACCESSAT       => files.faccessat(),
        // Shortcut: all pages stay read/write/execute (also guard pages).
        MPROTECT        => sys::ignore,
        MUNMAP          => sys::mem::munmap,

        // glibc's startup.
        SET_TID_ADDRESS => sys::process::set_tid_address,
        SET_ROBUST_LIST => sys::thread::set_robust_list,
        RSEQ            => sys::thread::rseq_unavailable,
        PRLIMIT64       => sys::process::prlimit64,
        GETRANDOM       => sys::random::getrandom_deterministic,

        // Threads: glibc's pthread_create (clone3, with a signal handler for
        // cancellation and all signals blocked around it), libc++'s static
        // guard and mutex/condition variable (futexes), thread exit.
        CLONE3          => sys::thread::clone3,
        FUTEX           => sys::thread::futex,
        EXIT            => sys::thread::exit_thread,
        GETTID          => sys::thread::gettid,
        RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
        // Shortcut: glibc installs each thread stack's guard page with
        // madvise(MADV_GUARD_INSTALL = 0x66); not enforced (as with mprotect,
        // all pages are accessible).
        MADVISE         => sys::ignore,

        WRITE           => fds.write(),
        EXIT_GROUP      => sys::process::exit,
    });
    k.exit_code(p);
}
