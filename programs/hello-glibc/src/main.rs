//! Kernel for `hello-glibc`: a dynamically linked C program. The kernel
//! loads glibc's dynamic loader (named in the program's `PT_INTERP`), which
//! loads the shared libraries from the in-memory files. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr, sys};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/hello-glibc"), &["./hello-glibc", "one", "two words"]);
    k.env(&["GREETING=hi there"]);

    // Files: glibc's dynamic loader and the libraries the program needs,
    // where Fedora keeps them (the loader's default search path is /lib64).
    // Read-only, served in place: nothing here writes files.
    let root = sys::fs::ReadOnly::new();
    root.file("/lib/ld-linux-aarch64.so.1", include_bytes!("../bin/lib/ld-linux-aarch64.so.1"));
    root.file("/lib64/libc.so.6", include_bytes!("../bin/lib/libc.so.6"));
    root.file("/lib64/libm.so.6", include_bytes!("../bin/lib/libm.so.6"));
    root.file("/lib64/libdl.so.2", include_bytes!("../bin/lib/libdl.so.2"));
    // File descriptors (stdin, stdout, stderr, open files) and the path
    // syscalls; the kernel finds the dynamic loader through `files` too.
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);

    // The dynamic loader: open, read and map each library.
    k.syscall(nr::BRK, sys::mem::brk);
    k.syscall(nr::MMAP, fds.mmap()); // anonymous memory and file mappings
    k.syscall(nr::OPENAT, files.openat());
    k.syscall(nr::READ, fds.read());
    k.syscall(nr::FSTAT, fds.fstat());
    k.syscall(nr::CLOSE, fds.close());
    k.syscall(nr::FACCESSAT, files.faccessat());
    // Shortcut: all pages stay read/write/execute.
    k.syscall(nr::MPROTECT, sys::ignore);
    // Shortcut: memory is never freed.
    k.syscall(nr::MUNMAP, sys::ignore);

    // glibc's startup.
    k.syscall(nr::SET_TID_ADDRESS, sys::process::set_tid_address);
    k.syscall(nr::SET_ROBUST_LIST, sys::thread::set_robust_list);
    k.syscall(nr::RSEQ, sys::thread::rseq_unavailable);
    k.syscall(nr::PRLIMIT64, sys::process::prlimit64);
    k.syscall(nr::GETRANDOM, sys::random::getrandom_deterministic);

    k.syscall(nr::WRITE, fds.write());
    k.syscall(nr::EXIT_GROUP, sys::process::exit);
}
