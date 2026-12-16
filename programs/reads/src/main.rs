//! Kernel for read tracking (`Files::inputs`, `purebin_posix::fs::Reads`).
//! A program reads part of a tracked file system. At its exit the harness
//! prints what was recorded, checks the reads again with nothing changed
//! (none re-reads), edits the file system and checks which edits count as
//! changes. See NOTES.md.

#![no_std]
#![no_main]

use core::str;

use purebin_machine::{Failure, Kernel, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Reads, Source, Tree, Var};
use purebin_posix::{console, fd, mem, process};

purebin_machine::entry!(setup);

/// Prints what `reads.changed()` says after the edit `what`, and how
/// many of the paths read it looked at again.
fn check(reads: &Reads, what: &str) {
    let before = reads.rereads();
    let result = reads.changed();
    let again = reads.rereads() - before;
    match result {
        Some(path) => println!(
            "{what}: changed {} ({again} paths re-read)",
            str::from_utf8(&path).unwrap_or("?")
        ),
        None => println!("{what}: unchanged ({again} paths re-read)"),
    }
}

purebin_machine::handler! {
    /// `exit_group(status)`: reports the reads, tries edits, ends the
    /// kernel.
    fn exit_and_check(this: &(&'static Reads, &'static Source), ctx, status: i32) -> SysResult {
        let (reads, src) = *this;
        println!("-- reads of /src:");
        for line in reads.lines() {
            println!("{line}");
        }
        // The cost of watching: checked again as a rule watching it would,
        // 30 times with nothing changed. None compares what was read with
        // the source, since it still holds the tree the run was given.
        let unchanged = (0..30).filter(|_| reads.changed().is_none()).count();
        println!("-- {unchanged} checks with nothing changed: re-read {}x", reads.rechecks());
        let set = reads.read_set(); // checked after the edits below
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
        // Trees built anew with every hash known, as a host directory's
        // are after each change (its listings give the hashes). What has
        // the same hash in both holds without sharing anything.
        src.tree().hash();
        src.set(copy(b"console.log('c')\n"));
        check(reads, "the same tree built anew");
        src.set(copy(b"console.log('C')\n"));
        check(reads, "built anew, a read file in lib changed");
        // Once per check after an edit that gave another tree. Each re-reads
        // only the paths under what the edit made new: the root and the
        // edited path.
        println!("-- re-read {}x in all", reads.rechecks());
        // The reads as a run keeps them, checked against the source as the
        // run found it, and as the cache finds them: by their shape and
        // hash. A link to `-` and a name with a tab hold, and a new target
        // of that link is noticed.
        let holds = |what: &str| {
            let says = |holds| if holds { "hold" } else { "don't hold" };
            let now = Reads::values_in(src, &set.shape()).expect("a set's shape");
            let (kept, cached) = (set.holds_in(src), now.digest() == set.digest());
            println!("{what}: the reads {}, in the cache {}", says(kept), says(cached));
        };
        src.set(copy(b"console.log('c')\n"));
        holds("as the run found it");
        src.remove("/dash");
        src.symlink("/dash", "-x");
        holds("a link to \"-\", new target");
        src.remove("/dash");
        src.symlink("/dash", "-");
        holds("  and back");
        reads.clear();
        check(reads, "after clear");
        process::exit(ctx, [status as u64, 0, 0, 0, 0, 0])
    }
}

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../bin/reads"),
        &["reads"],
    );

    let root = Tree::empty();
    let src = Source::new();
    src.file("/a.js", b"console.log('a')\n");
    src.file("/b.js", b"console.log('b')\n");
    src.file("/unused.js", b"never read\n");
    src.file("/meta.txt", b"twelve bytes\n");
    src.file("/lib/c.js", b"console.log('c')\n");
    src.file("/lib/d.js", b"console.log('d')\n");
    src.symlink("/link", "b.js");
    src.symlink("/dash", "-");
    src.file("/-", b"dash\n");
    src.file("/-x", b"dash x\n");
    src.file("/tab\tname", b"tab\n");
    let fds = Fds::new(p);
    let files = Files::new(fds, root);
    files.mount("/src", src); // a Source: an input, its reads recorded
    let reads = files.inputs()[1]; // [0]: the root's

    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS   => process::set_tid_address,
        IOCTL             => console::ioctl_not_a_tty,
        OPENAT            => files.openat(),
        NEWFSTATAT        => files.newfstatat(),
        FACCESSAT         => files.faccessat(),
        FCNTL             => fds.fcntl(),
        GETDENTS64        => fds.getdents64(),
        SCHED_GETAFFINITY => process::sched_getaffinity_all_cpus,
    });
    let edits: &'static (&'static Reads, &'static Source) = alloc_pair(reads, src);
    purebin_machine::syscalls!(p, {
        EXIT_GROUP => move |ctx, args| exit_and_check(edits, ctx, args),
    });
    p
}

/// The source's files as a tree of its own, with `lib/c.js` holding `c`,
/// its hashes computed.
fn copy(c: &'static [u8]) -> Tree {
    let t = Tree::empty()
        .file("/a.js", b"console.log('a')\n")
        .file("/b.js", b"console.log('b')\n")
        .file("/unused.js", b"changed, but never read\n")
        .file("/meta.txt", b"twelve bytes\n")
        .file("/lib/c.js", c)
        .file("/lib/d.js", b"console.log('d')\n")
        .symlink("/link", "b.js")
        .symlink("/dash", "-")
        .file("/-", b"dash\n")
        .file("/-x", b"dash x\n")
        .file("/tab\tname", b"tab\n");
    t.hash();
    t
}

/// The pair, for the exit handler: a closure holds at most 16 bytes, but
/// a handler takes one argument.
fn alloc_pair(
    reads: &'static Reads,
    src: &'static Source,
) -> &'static (&'static Reads, &'static Source) {
    extern crate alloc;
    alloc::boxed::Box::leak(alloc::boxed::Box::new((reads, src)))
}
