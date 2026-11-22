//! Kernel for `hostfs`: a host directory (`share/`, over 9P) mounted
//! read-only at /app, checked against Linux. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/hostfs"), &["hostfs"]);

    // `/` in RAM, the host directory at /app.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    files.mount("/app", sys::fs::Host::new(purebin::host_dir!("../share")));

    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
    p.syscall(nr::READLINKAT, files.readlinkat());
    p.syscall(nr::OPENAT, files.openat());
    p.syscall(nr::CLOSE, fds.close());
    p.syscall(nr::WRITEV, sys::console::writev);
    p.syscall(nr::READ, fds.read());
    p.syscall(nr::LSEEK, fds.lseek());
    p.syscall(nr::NEWFSTATAT, files.newfstatat());
    p.syscall(nr::FACCESSAT, files.faccessat());
    p.syscall(nr::MKDIRAT, files.mkdirat());
    p.syscall(nr::UNLINKAT, files.unlinkat());
    p.syscall(nr::FCNTL, fds.fcntl());
    p.syscall(nr::MMAP, sys::mem::mmap);
    p.syscall(nr::MUNMAP, sys::ignore);
    p.syscall(nr::GETDENTS64, fds.getdents64());
    p.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
}
