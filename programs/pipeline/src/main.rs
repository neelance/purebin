//! Kernel for a pipeline, `gen | wc`: two programs, each with its
//! own address space, descriptor table and syscall handlers, connected by a
//! pipe. Expected output comes from the same pipeline on Linux. See NOTES.md.

#![no_std]
#![no_main]

use purebin::Kernel;
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    // The pipe: gen's stdout feeds wc's stdin.
    let (r, w) = sys::pipe::new();

    // gen (`user/gen.c`) writes ~100 KB, more than the pipe holds.
    let gen_ = k.process(purebin::include_aligned!("../bin/gen"), &["gen"]);
    let gen_fds = sys::fd::Fds::new(gen_);
    gen_fds.set(1, w);
    purebin::syscalls!(gen_, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        IOCTL           => sys::console::ioctl_not_a_tty,
        WRITEV          => gen_fds.writev(),
        EXIT_GROUP      => sys::process::exit,
    });

    // wc reads the pipe until gen has exited (end of file) and prints
    // to the console. Its exit code is the kernel's (`exit_code::last`).
    let wc = k.process(purebin::include_aligned!("../bin/wc"), &["wc"]);
    let wc_fds = sys::fd::Fds::new(wc);
    wc_fds.set(0, r);

    purebin::syscalls!(wc, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        IOCTL           => sys::console::ioctl_not_a_tty,
        READ            => wc_fds.read(),
        WRITEV          => wc_fds.writev(),
        EXIT_GROUP      => sys::process::exit,
    });
    k.exit_code(purebin::exit_code::last(&[gen_, wc])); // both run; wc's status, as a shell's
}
