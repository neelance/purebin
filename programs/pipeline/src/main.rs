//! Kernel for a pipeline, `lua /gen.lua | wc`: two programs, each with its
//! own address space, descriptor table and syscall handlers, connected by a
//! pipe. Expected output comes from the same pipeline on Linux. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    // The pipe: lua's stdout feeds wc's stdin.
    let (r, w) = sys::pipe::new();

    // lua runs a script that writes ~100 KB, more than the pipe holds.
    let lua = k.program(purebin::include_aligned!("../bin/lua"), &["lua", "/gen.lua"]);
    let root = sys::fs::ReadOnly::new();
    root.file("/gen.lua", include_bytes!("../files/gen.lua"));
    let lua_fds = sys::fd::Fds::new(lua);
    lua_fds.set(1, w);
    let files = sys::fs::Files::new(lua_fds, root);

    purebin::syscalls!(lua, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        CLOCK_GETTIME     => sys::time::clock_gettime,
        MMAP              => sys::mem::mmap,
        MUNMAP            => sys::mem::munmap,
        OPENAT            => files.openat(),
        READ              => lua_fds.read(),
        READV             => lua_fds.readv(),
        LSEEK             => lua_fds.lseek(),
        CLOSE             => lua_fds.close(),
        // lua.c installs a SIGINT handler while the script runs.
        RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,
        IOCTL             => sys::console::ioctl_not_a_tty,
        WRITEV            => lua_fds.writev(),
        EXIT_GROUP        => sys::process::exit,
    });

    // wc reads the pipe until lua has exited (end of file) and prints
    // to the console. It is added last, so its exit code is the kernel's.
    let wc = k.program(purebin::include_aligned!("../bin/wc"), &["wc"]);
    let wc_fds = sys::fd::Fds::new(wc);
    wc_fds.set(0, r);

    purebin::syscalls!(wc, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        IOCTL           => sys::console::ioctl_not_a_tty,
        READ            => wc_fds.read(),
        WRITEV          => wc_fds.writev(),
        EXIT_GROUP      => sys::process::exit,
    });
    k.exit_code(purebin::exit_code::last(&[lua, wc])); // both run; wc's status, as a shell's
}
