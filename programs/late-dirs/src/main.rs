//! Kernel for a tree whose directories come late: each directory's
//! entries arrive a while after something first looks into it, as a large
//! tree's from a store would. `ops` (`user/ops.rs`) makes every file
//! syscall on such a tree and on the same one that is all there. See
//! NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use futures_util::FutureExt;
use purebin_machine::clock::{Timer, uptime_ns};
use purebin_machine::syscall::Errno;
use purebin_machine::{Failure, Kernel, KernelLocked, Process, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Item, Lost, Tree, TreeBuilder, Var};
use purebin_posix::spawn::Processes;
use purebin_posix::{fd, mem, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

const OPS: &[u8] = purebin_machine::include_aligned!("../bin/ops");
/// How long a directory's entries take (ns).
const LATE: u64 = 2_000_000;

/// The directories whose entries something asked for, each time.
static ASKED: KernelLocked<RefCell<Vec<String>>> = KernelLocked::new(RefCell::new(Vec::new()));

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let mut here = Tree::empty()
        .file("/exec/ops", OPS)
        .symlink("/lstat/link", "f")
        .symlink("/link/to-target", "../target/sub/f")
        .symlink("/readlink/link", "somewhere")
        .dir("/rmdir/empty");
    for f in [
        "/untouched/f",
        "/stat/f",
        "/missing/f",
        "/notdir/f",
        "/target/sub/f",
        "/open/f",
        "/deep/a/b/f",
        "/dotdot/f",
        "/dotdot/sub/f",
        "/list/f",
        "/list/sub/f",
        "/access/f",
        "/openat/sub/f",
        "/chdir/sub/f",
        "/mkdir/sub/f",
        "/create/f",
        "/append/f",
        "/truncate/f",
        "/symlink/f",
        "/unlink/f",
        "/from/f",
        "/to/sub/f",
        "/rmdir/full/f",
    ] {
        here = here.file(f, b"text");
    }
    let timer = Timer::new();
    let late = late(timer, &here, "");
    let mut b = TreeBuilder::new();
    b.dir_fetched("/gone", [0; 32], async { Err(Lost) }.boxed_local().shared());
    let gone = b.finish();
    println!("the same hash: {}", late.hash() == here.hash());

    let procs = Processes::new();
    let again = procs.program_at(k, "again", "/d/exec/ops", |p, fds, files| {
        syscalls(p, fds, files);
    });
    // The binary is in the tree too, so a run waits for it to start.
    let tool = Tool::new(k, "/d/exec/ops", move |p, fds, files| {
        procs.started(p, fds, files);
        syscalls(p, fds, files);
        purebin_machine::syscalls!(p, { EXECVE => procs.execve() });
    })
    .stdout_to("/printed");
    let [on_here, on_late] = [here, late].map(|tree| {
        let tool = tool.mount("/d", tree);
        procs.adopt(tool.program(), |_, _, _| {});
        procs.on_exec(tool.program(), move |e| match e.path() {
            "/d/exec/ops" => e.run(again),
            _ => e.refuse(Errno::ENOENT),
        });
        tool.run(&[])
    });
    let whole = Tree::stored([0; 32], async { Err(Lost) }.boxed_local().shared());
    let [on_gone, on_whole_gone] = [gone.at("/gone"), whole].map(|gone| {
        tool.mount("/d", Tree::empty().file("/exec/ops", OPS))
            .mount("/d/gone", gone)
            .run(&["gone"])
    });

    async move {
        purebin_run::first_failure(&[on_here, on_late, on_gone, on_whole_gone]).await?;
        let printed = |run: &'static purebin_run::Run| run.output().tree().read("/printed");
        let (a, b) = (printed(on_here), printed(on_late));
        print(b.as_deref());
        println!("-- all there, late: printed the same {}", a.as_deref() == b.as_deref());
        println!("   wrote the same {}", on_here.output().tree().is(&on_late.output().tree()));
        println!("   read the same {}", on_here.last_reads() == on_late.last_reads());
        let mut asked = ASKED.borrow().clone();
        let times = asked.len();
        asked.sort();
        asked.dedup();
        println!("   each asked for once: {}", asked.len() == times);
        println!("   asked for {} directories: {}", times, asked.join(" "));
        println!("-- entries that can't be had:");
        print(printed(on_gone).as_deref());
        println!("-- a tree that can't be had:");
        print(printed(on_whole_gone).as_deref());
        Ok(())
    }
}

/// `tree`, at `at` of the whole, with every directory below its root
/// known only by its hash: its entries come [`LATE`] after they're first
/// asked for, and so on inside.
fn late(timer: &'static Timer, tree: &Tree, at: &str) -> Tree {
    let mut b = TreeBuilder::new();
    for (path, item) in tree.walk() {
        let path = core::str::from_utf8(&path).expect("the test's names are text");
        if path.rfind('/') != Some(0) {
            continue; // deeper: in its directory's
        }
        match item {
            Item::File { bytes } => b.file_bytes(path, bytes.expect("embedded")),
            Item::Link(target) => b.symlink(path, &target),
            Item::Dir => {
                let dir = tree.at(path);
                let at = [at, path].concat();
                let hash = dir.hash();
                let entries = async move {
                    ASKED.borrow_mut().push(at.clone());
                    timer.until(uptime_ns() + LATE).await;
                    Ok(late(timer, &dir, &at))
                };
                b.dir_fetched(path, hash, entries.boxed_local().shared());
            }
        }
    }
    b.finish()
}

fn print(text: Option<&[u8]>) {
    let text = text.map_or("(nothing)", |t| core::str::from_utf8(t).unwrap_or("?"));
    println!("{}", text.trim_end());
}

fn syscalls(p: &Process, fds: &'static Fds, files: &'static Files) {
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT     => files.openat(),
        NEWFSTATAT => files.newfstatat(),
        FACCESSAT  => files.faccessat(),
        READLINKAT => files.readlinkat(),
        CHDIR      => files.chdir(),
        GETDENTS64 => fds.getdents64(),
        FCNTL      => fds.fcntl(),
        MKDIRAT    => files.mkdirat(),
        TRUNCATE   => files.truncate(),
        SYMLINKAT  => files.symlinkat(),
        UNLINKAT   => files.unlinkat(),
        RENAMEAT   => files.renameat(),
    });
}
