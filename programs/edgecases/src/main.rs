//! Kernel for `edgecases`: Linux behaviors found by comparing purebin with
//! gVisor and Starnix (futex, epoll, mmap/brk, read/write, paths). Expected
//! output comes from real Linux. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.process(purebin_machine::include_aligned!("../bin/edgecases"), &["edgecases"]);

    // Files (a tree at /, which the program writes over in its layer),
    // file descriptors (stdin, stdout, stderr, open files), the path
    // syscalls over them, and eventfd/epoll.
    let root = purebin_posix::fs::Tree::empty();
    let fds = purebin_posix::fd::Fds::new(p);
    let files = purebin_posix::fs::Files::new(fds, root);
    let poll = purebin_posix::poll::Poll::new(fds);
    let pipes = purebin_posix::pipe::Pipes::new(fds);

    // Static musl C.
    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_posix::fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        // Threads: pthread_create/join, mutex, condition variable, usleep.
        // Shortcut: guard pages are not enforced (all pages are RWX).
        MPROTECT        => purebin_posix::ignore,
        // Shortcut: no signal is ever delivered.
        RT_SIGPROCMASK  => purebin_posix::signal::rt_sigprocmask_ignore,
        RT_SIGACTION    => purebin_posix::signal::rt_sigaction_ignore,
        CLONE           => purebin_posix::thread::clone,
        FUTEX           => purebin_posix::thread::futex,
        EXIT            => purebin_posix::thread::exit_thread,
        NANOSLEEP       => purebin_posix::thread::nanosleep,
        CLOCK_NANOSLEEP => purebin_posix::thread::clock_nanosleep,
        CLOCK_GETTIME   => purebin_posix::time::clock_gettime,

        // epoll and eventfd.
        EVENTFD2        => poll.eventfd2(),

        // Files.
        OPENAT          => files.openat(),
        PREAD64         => fds.pread64(),
        PWRITE64        => fds.pwrite64(),
        FCNTL           => fds.fcntl(),
        DUP             => fds.dup(),
        DUP3            => fds.dup3(),
        FSTAT           => fds.fstat(),
        NEWFSTATAT      => files.newfstatat(),
        UNLINKAT        => files.unlinkat(),
        MKDIRAT         => files.mkdirat(),
        GETDENTS64      => fds.getdents64(),
        RENAMEAT        => files.renameat(),
        PIPE2           => pipes.pipe2(),
        FTRUNCATE       => fds.ftruncate(),
    });
    poll.register_epoll(p); // epoll_create1, epoll_ctl, epoll_pwait
    k.exit_code(p);
}
