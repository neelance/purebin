//! Kernel for `hello-glibc`: a dynamically linked C program. The kernel
//! loads glibc's dynamic loader (named in the program's `PT_INTERP`), which
//! loads the shared libraries from the in-memory files. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/hello-glibc"), &["./hello-glibc", "one", "two words"]);
    p.env(&["GREETING=hi there"]);

    // Files: glibc's dynamic loader and the libraries the program needs,
    // where Fedora keeps them (the loader's default search path is /lib64).
    // Read-only, served in place: nothing here writes files.
    let root = sys::fs::ReadOnly::new();
    root.file("/lib/ld-linux-aarch64.so.1", purebin::include_aligned!("../bin/lib/ld-linux-aarch64.so.1"));
    root.file("/lib64/libc.so.6", purebin::include_aligned!("../bin/lib/libc.so.6"));
    root.file("/lib64/libm.so.6", purebin::include_aligned!("../bin/lib/libm.so.6"));
    root.file("/lib64/libdl.so.2", purebin::include_aligned!("../bin/lib/libdl.so.2"));
    // File descriptors (stdin, stdout, stderr, open files) and the path
    // syscalls; the kernel finds the dynamic loader through `files` too.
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
        // Shortcut: all pages stay read/write/execute.
        MPROTECT        => sys::ignore,
        MUNMAP          => sys::mem::munmap,

        // glibc's startup.
        SET_TID_ADDRESS => sys::process::set_tid_address,
        SET_ROBUST_LIST => sys::thread::set_robust_list,
        RSEQ            => sys::thread::rseq_unavailable,
        PRLIMIT64       => sys::process::prlimit64,
        GETRANDOM       => sys::random::getrandom_deterministic,

        WRITE           => fds.write(),
        EXIT_GROUP      => sys::process::exit,
    });
    k.exit_code(p);
}
