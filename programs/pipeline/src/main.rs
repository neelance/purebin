//! Kernel for a pipeline, `lua /gen.lua | wc`: two programs, each with its
//! own address space, descriptor table and syscall handlers, connected by a
//! pipe. Expected output comes from the same pipeline on Linux. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    // The pipe: lua's stdout feeds wc's stdin.
    let (r, w) = sys::pipe::new();

    // lua runs a script that writes ~100 KB, more than the pipe holds.
    let lua = k.program(purebin::include_aligned!("../bin/lua"), &["lua", "/gen.lua"]);
    let root = sys::fs::ReadOnly::new();
    root.file("/gen.lua", include_bytes!("../files/gen.lua"));
    let lua_fds = sys::fd::Fds::new();
    lua_fds.set(1, w);
    let files = sys::fs::Files::new(lua_fds, root);

    lua.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    lua.syscall(nr::SCHED_GETAFFINITY, sys::process::sched_getaffinity_one_cpu);
    lua.syscall(nr::CLOCK_GETTIME, sys::time::clock_gettime);
    lua.syscall(nr::MMAP, sys::mem::mmap);
    // Shortcut: memory is never freed.
    lua.syscall(nr::MUNMAP, sys::ignore);
    lua.syscall(nr::OPENAT, files.openat());
    lua.syscall(nr::READ, lua_fds.read());
    lua.syscall(nr::READV, lua_fds.readv());
    lua.syscall(nr::LSEEK, lua_fds.lseek());
    lua.syscall(nr::CLOSE, lua_fds.close());
    // lua.c installs a SIGINT handler while the script runs.
    lua.syscall(nr::RT_SIGACTION, sys::signal::rt_sigaction_ignore);
    lua.syscall(nr::RT_SIGPROCMASK, sys::signal::rt_sigprocmask_ignore);
    lua.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    lua.syscall(nr::WRITEV, lua_fds.writev());
    lua.syscall(nr::EXIT_GROUP, sys::process::exit);

    // wc reads the pipe until lua has exited (end of file) and prints
    // to the console. It is added last, so its exit code is the kernel's.
    let wc = k.program(purebin::include_aligned!("../bin/wc"), &["wc"]);
    let wc_fds = sys::fd::Fds::new();
    wc_fds.set(0, r);

    wc.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    wc.syscall(nr::IOCTL, sys::console::ioctl_not_a_tty);
    wc.syscall(nr::READ, wc_fds.read());
    wc.syscall(nr::WRITEV, wc_fds.writev());
    wc.syscall(nr::EXIT_GROUP, sys::process::exit);
}
