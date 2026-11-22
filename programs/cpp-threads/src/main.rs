//! Kernel for `cpp-threads`: a dynamically linked C++ program (glibc,
//! libc++ linked in) using std::thread, mutexes, condition variables,
//! exceptions across threads and thread_local. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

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
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);

    // The dynamic loader: open, read and map each library.
    p.syscall(nr::BRK, sys::mem::brk);
    p.syscall(nr::MMAP, fds.mmap()); // anonymous memory and file mappings
    p.syscall(nr::OPENAT, files.openat());
    p.syscall(nr::READ, fds.read());
    p.syscall(nr::FSTAT, fds.fstat());
    p.syscall(nr::CLOSE, fds.close());
    p.syscall(nr::FACCESSAT, files.faccessat());
    // Shortcut: all pages stay read/write/execute (also guard pages).
    p.syscall(nr::MPROTECT, sys::ignore);
    // Shortcut: memory is never freed.
    p.syscall(nr::MUNMAP, sys::ignore);

    // glibc's startup.
    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::SET_ROBUST_LIST, sys::thread::set_robust_list);
    p.syscall(nr::RSEQ, sys::thread::rseq_unavailable);
    p.syscall(nr::PRLIMIT64, sys::process::prlimit64);
    p.syscall(nr::GETRANDOM, sys::random::getrandom_deterministic);

    // Threads: glibc's pthread_create (clone3, with a signal handler for
    // cancellation and all signals blocked around it), libc++'s static
    // guard and mutex/condition variable (futexes), thread exit.
    p.syscall(nr::CLONE3, sys::thread::clone3);
    p.syscall(nr::FUTEX, sys::thread::futex);
    p.syscall(nr::EXIT, sys::thread::exit_thread);
    p.syscall(nr::GETTID, sys::thread::gettid);
    p.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    p.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    // Shortcut: glibc installs each thread stack's guard page with
    // madvise(MADV_GUARD_INSTALL = 0x66); not enforced (as with mprotect,
    // all pages are accessible).
    p.syscall(nr::MADVISE, sys::ignore);

    p.syscall(nr::WRITE, fds.write());
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
