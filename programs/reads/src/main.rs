//! Kernel for read tracking (`Files::inputs`, `purebin_posix::fs::Reads`): a program
//! reads part of a tracked file system; at its exit the harness prints
//! what was recorded, checks the reads again with nothing changed (only
//! the first check re-reads), edits the file system and checks which
//! edits count as changes. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin_machine::{Ctx, Errno, Kernel, SysResult, nr, println};
use purebin_posix::fs::{Reads, Source, Tree};

purebin_machine::entry!(setup);

/// Prints what `reads.changed()` says after the edit `what`.
fn check(reads: &Reads, what: &str) {
    match reads.changed() {
        Some(path) => println!("{what}: changed {}", core::str::from_utf8(&path).unwrap_or("?")),
        None => println!("{what}: unchanged"),
    }
}

purebin_machine::handler! {
    /// `exit_group(status)`: report the reads, try edits, end the kernel.
    fn exit_and_check(this: &(&'static Reads, &'static Source), ctx, status: i32) -> SysResult {
        let (reads, src) = *this;
        println!("-- reads of /src:");
        for line in reads.lines() {
            println!("{line}");
        }
        // The cost of watching: checked again as a rule watching it would,
        // 30 times with nothing changed. Only the first compares what was
        // read with the source (re-reads it); the others see the tree it
        // verified.
        let unchanged = (0..30).filter(|_| reads.changed().is_none()).count();
        println!("-- {unchanged} checks with nothing changed: re-read {}x", reads.rechecks());
        println!("-- edits:");
        check(reads, "nothing");
        src.remove("/unused.js");
        src.file("/unused.js", b"changed, but never read\n");
        check(reads, "a file never read");
        src.remove("/a.js");
        src.file("/a.js", b"console.log('a')\n");
        check(reads, "a read file, same contents");
        src.remove("/a.js");
        src.file("/a.js", b"console.log('A')\n");
        check(reads, "a read file, new contents");
        src.remove("/a.js");
        src.file("/a.js", b"console.log('a')\n");
        check(reads, "  and back");
        src.file("/missing.js", b"now it exists\n");
        check(reads, "a missing file created");
        src.remove("/missing.js");
        src.file("/lib/new.js", b"new\n");
        check(reads, "a file added to a listed directory");
        src.remove("/lib/new.js");
        src.file("/none", b"a file where a directory was looked for\n");
        check(reads, "a file in the way of a missing path");
        src.remove("/none");
        src.remove("/meta.txt");
        src.file("/meta.txt", b"twelve bytes+\n");
        check(reads, "a stat-only file, new size");
        src.remove("/meta.txt");
        src.file("/meta.txt", b"twelve bytes\n");
        src.remove("/link");
        src.symlink("/link", "lib/c.js");
        check(reads, "a followed link, new target");
        src.remove("/link");
        src.symlink("/link", "b.js");
        check(reads, "everything back");
        // Once per check after an edit, and the first.
        println!("-- re-read {}x in all", reads.rechecks());
        reads.clear();
        check(reads, "after clear");
        purebin_posix::process::exit(ctx, [status as u64, 0, 0, 0, 0, 0])
    }
}

fn setup(k: &mut Kernel) {
    let p = k.process(purebin_machine::include_aligned!("../bin/reads"), &["reads"]);

    let root = Tree::empty();
    let src = Source::new();
    src.file("/a.js", b"console.log('a')\n");
    src.file("/b.js", b"console.log('b')\n");
    src.file("/unused.js", b"never read\n");
    src.file("/meta.txt", b"twelve bytes\n");
    src.file("/lib/c.js", b"console.log('c')\n");
    src.file("/lib/d.js", b"console.log('d')\n");
    src.symlink("/link", "b.js");
    let fds = purebin_posix::fd::Fds::new(p);
    let files = purebin_posix::fs::Files::new(fds, root);
    files.mount("/src", src); // a Source: an input, its reads recorded
    let reads = files.inputs()[1]; // [0]: the root's

    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS   => purebin_posix::process::set_tid_address,
        IOCTL             => purebin_posix::console::ioctl_not_a_tty,
        OPENAT            => files.openat(),
        CLOSE             => fds.close(),
        READ              => fds.read(),
        WRITEV            => fds.writev(),
        NEWFSTATAT        => files.newfstatat(),
        FACCESSAT         => files.faccessat(),
        FCNTL             => fds.fcntl(),
        GETDENTS64        => fds.getdents64(),
        MMAP              => purebin_posix::mem::mmap,
        MUNMAP            => purebin_posix::mem::munmap,
        SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
    });
    let edits: &'static (&'static Reads, &'static Source) = alloc_pair(reads, src);
    purebin_machine::syscalls!(p, {
        EXIT_GROUP => move |ctx, args| exit_and_check(edits, ctx, args),
    });
    k.exit_code(p);
}

/// The pair, for the exit handler (a closure holds at most 16 bytes, but a
/// handler takes one argument).
fn alloc_pair(reads: &'static Reads, src: &'static Source) -> &'static (&'static Reads, &'static Source) {
    extern crate alloc;
    alloc::boxed::Box::leak(alloc::boxed::Box::new((reads, src)))
}
