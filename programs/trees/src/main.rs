//! Kernel for `purebin_posix::fs::Tree` and `Var`: updates leave the old tree as it
//! was and share what they didn't touch, hashes follow contents, a
//! program reads a tree mounted read-only, and a variable edited during a
//! run doesn't change what that run sees. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin_machine::{Kernel, println};
use purebin_posix::fs::{Files, Source, Tree, Var};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let t1 = Tree::empty().file("/src/a.txt", b"alpha\n").file("/doc/readme", b"read me\n");
    let t2 = t1.file("/src/b.txt", b"beta\n").symlink("/link", b"src/a.txt");
    println!("t1 unchanged by t2's file: {}", t1.get("/src/b.txt").is_none());
    println!("t2 shares /doc with t1: {}", t2.same_node(&t1, "/doc"));
    println!("t2 has its own /src: {}", !t2.same_node(&t1, "/src"));
    let t3 = Tree::empty().symlink("/link", b"src/a.txt").file("/src/b.txt", b"beta\n").file("/doc/readme", b"read me\n").file("/src/a.txt", b"alpha\n");
    println!("built in another order, same hash: {}", t2.hash() == t3.hash());
    println!("t1 and t2 hash differently: {}", t1.hash() != t2.hash());
    println!("t2 without b.txt hashes as t1: {}", t2.remove("/src/b.txt").remove("/link").hash() == t1.hash());
    let view: &'static purebin_posix::fs::TreeFs = alloc::boxed::Box::leak(alloc::boxed::Box::new(t2.view()));
    println!("t2's view, read back, hashes as t2: {}", Tree::from_fs(view).hash() == t2.hash());

    // `user/show.c`: prints files of /data, then /src/a.txt twice.
    let p = k.process(purebin_machine::include_aligned!("../bin/show"), &["show"]);
    let fds = purebin_posix::fd::Fds::new(p);
    let files = Files::new(fds, Tree::empty());
    files.mount("/data", t2.clone());
    // A variable: the run is given its tree as the run starts.
    let src = Source::new();
    src.file("/a.txt", b"one\n");
    files.mount("/src", src);
    // Between the run's two reads of /src/a.txt: a new tree.
    let edit = move |_ctx: &mut purebin_machine::syscall::Ctx, _args: [u64; 6]| -> purebin_machine::syscall::SysResult {
        src.file("/a.txt", b"two\n");
        println!("-- /src/a.txt edited: the source now says {}", src.tree().read("/a.txt").as_deref().map_or("?", |d| core::str::from_utf8(d).unwrap_or("?")).trim_end());
        Err(purebin_machine::syscall::Errno::ENOENT)
    };
    c_syscalls(p, fds, files);
    purebin_machine::syscalls!(p, {
        UNLINKAT          => edit,
    });
    k.exit_code(p);
}

/// What the C program here (musl, stdio) calls, of process `p`.
fn c_syscalls(p: &purebin_machine::Process, fds: &'static purebin_posix::fd::Fds, files: &'static purebin_posix::fs::Files) {
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
        SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
        OPENAT          => files.openat(),
        READV           => fds.readv(),
        WRITEV          => fds.writev(),
        CLOSE           => fds.close(),
        MMAP            => purebin_posix::mem::mmap,
        MUNMAP          => purebin_posix::mem::munmap,
        EXIT_GROUP      => purebin_posix::process::exit,
    });
}
