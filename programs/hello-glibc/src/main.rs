//! Kernel for `hello-glibc`: a dynamically linked C program. The kernel
//! loads glibc's dynamic loader (named in the program's `PT_INTERP`), which
//! loads the shared libraries from the in-memory files. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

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
    // Shortcut: all pages stay read/write/execute.
    p.syscall(nr::MPROTECT, sys::ignore);
    // Shortcut: memory is never freed.
    p.syscall(nr::MUNMAP, sys::ignore);

    // glibc's startup.
    p.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    p.syscall(nr::SET_ROBUST_LIST, sys::thread::set_robust_list);
    p.syscall(nr::RSEQ, sys::thread::rseq_unavailable);
    p.syscall(nr::PRLIMIT64, sys::process::prlimit64);
    p.syscall(nr::GETRANDOM, sys::random::getrandom_deterministic);

    p.syscall(nr::WRITE, fds.write());
    p.syscall(nr::EXIT_GROUP, sys::process::exit);
}
