//! Kernel for `sys::fs::Tree` and `Var`: updates leave the old tree as it
//! was and share what they didn't touch, hashes follow contents, a
//! program reads a tree mounted read-only, and a variable edited during a
//! run doesn't change what that run sees. See NOTES.md.

#![no_std]
#![no_main]

use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::fs::{Files, Ram, Source, Tree, Var};

purebin::entry!(setup);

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
    let ram = Ram::new();
    ram.file("/src/a.txt", b"alpha\n").file("/src/b.txt", b"beta\n").file("/doc/readme", b"read me\n").symlink("/link", "src/a.txt");
    println!("a Ram with t2's files hashes as t2: {}", Tree::from_fs(ram).hash() == t2.hash());
    let view = t2.mount();
    println!("t2's mounted view, read back, hashes as t2: {}", Tree::from_fs(view).hash() == t2.hash());

    let p = k.program(purebin::include_aligned!("../bin/lua"), &["lua", "/show.lua"]);
    let root = Ram::new();
    root.file("/show.lua", include_bytes!("../files/show.lua"));
    let fds = sys::fd::Fds::new(p);
    let files = Files::new(fds, root);
    files.mount("/data", view);
    // A variable: the run is given its tree as the run starts.
    let src = Source::new();
    src.file("/a.txt", b"one\n");
    files.mount("/src", src);
    // Between the run's two reads of /src/a.txt: a new tree.
    let edit = move |_ctx: &mut purebin::syscall::Ctx, _args: [u64; 6]| -> purebin::syscall::SysResult {
        src.file("/a.txt", b"two\n");
        println!("-- /src/a.txt edited: the source now says {}", core::str::from_utf8(&src.tree().read("/a.txt").unwrap_or(purebin::Bytes::from_static(b"?"))).unwrap_or("?").trim_end());
        Err(purebin::syscall::Errno::ENOENT)
    };
    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        CLOCK_GETTIME     => sys::time::clock_gettime,
        MMAP              => sys::mem::mmap,
        MREMAP            => sys::mem::mremap_copy,
        MUNMAP            => sys::mem::munmap,
        OPENAT            => files.openat(),
        READ              => fds.read(),
        READV             => fds.readv(),
        WRITE             => fds.write(),
        WRITEV            => fds.writev(),
        LSEEK             => fds.lseek(),
        CLOSE             => fds.close(),
        RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,
        IOCTL             => sys::console::ioctl_not_a_tty,
        UNLINKAT          => edit,
        EXIT_GROUP        => sys::process::exit,
    });
    k.exit_code(p);
}
