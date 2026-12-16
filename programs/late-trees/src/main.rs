//! Kernel for trees that come late: each of the trees mounted under `/d`
//! arrives a while after something first looks into it, as a store path
//! would. They're named, so a run starts without them. `ops`
//! (`user/ops.rs`) makes every file syscall on such trees and on the same
//! ones that are all there. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use core::cell::RefCell;

use futures_util::FutureExt;
use purebin_machine::clock::{Timer, uptime_ns};
use purebin_machine::syscall::Errno;
use purebin_machine::{Failure, Kernel, KernelLocked, Process, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Lost, Tree, Var};
use purebin_posix::spawn::Processes;
use purebin_posix::{fd, mem, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

const OPS: &[u8] = purebin_machine::include_aligned!("../bin/ops");
/// How long a tree takes (ns).
const LATE: u64 = 2_000_000;

/// The trees something asked for, each time.
static ASKED: KernelLocked<RefCell<Vec<&'static str>>> =
    KernelLocked::new(RefCell::new(Vec::new()));

/// Each directory of `/d` that is a tree of its own, and the files in it.
const TREES: &[(&str, &[&str])] = &[
    ("/d/untouched", &["/f"]),
    ("/d/stat", &["/f"]),
    ("/d/missing", &["/f"]),
    ("/d/notdir", &["/f"]),
    ("/d/lstat", &[]),
    ("/d/link", &[]),
    ("/d/target", &["/sub/f"]),
    ("/d/open", &["/f"]),
    ("/d/deep", &["/a/b/f"]),
    ("/d/dotdot", &["/f", "/sub/f"]),
    ("/d/list", &["/f", "/sub/f"]),
    ("/d/access", &["/f"]),
    ("/d/readlink", &[]),
    ("/d/openat", &["/sub/f"]),
    ("/d/chdir", &["/sub/f"]),
    ("/d/mkdir", &["/sub/f"]),
    ("/d/create", &["/f"]),
    ("/d/append", &["/f"]),
    ("/d/truncate", &["/f"]),
    ("/d/symlink", &["/f"]),
    ("/d/unlink", &["/f"]),
    ("/d/rename", &["/f", "/sub/f"]),
    ("/d/rmdir", &["/full/f"]),
    ("/d/exec", &[]),
];

/// The tree at `at` ([`TREES`]).
fn tree(at: &str, files: &[&str]) -> Tree {
    let t = match at {
        "/d/lstat" => Tree::empty().symlink("/link", "f"),
        "/d/link" => Tree::empty().symlink("/to-target", "../target/sub/f"),
        "/d/readlink" => Tree::empty().symlink("/link", "somewhere"),
        "/d/rmdir" => Tree::empty().dir("/empty"),
        "/d/exec" => Tree::empty().file("/ops", OPS),
        _ => Tree::empty(),
    };
    files.iter().fold(t, |t, f| t.file(f, b"text"))
}

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let timer = Timer::new();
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
    let [on_here, on_late] = [false, true].map(|late| {
        let tool = TREES.iter().fold(tool, |tool, &(at, files)| {
            let tree = tree(at, files);
            tool.mount(at, match late {
                false => tree.named(at),
                true => Tree::to_come(at, async move {
                    ASKED.borrow_mut().push(at);
                    timer.until(uptime_ns() + LATE).await;
                    Ok(tree)
                }),
            })
        });
        procs.adopt(tool.program(), |_, _, _| {});
        procs.on_exec(tool.program(), move |e| match e.path() {
            "/d/exec/ops" => e.run(again),
            _ => e.refuse(Errno::ENOENT),
        });
        tool.run(&[])
    });
    let gone = Tree::stored([0; 32], async { Err(Lost) }.boxed_local().shared());
    let on_gone = tool
        .mount("/d", Tree::empty().file("/exec/ops", OPS))
        .mount("/d/gone", gone)
        .run(&["gone"]);

    let listed = tool
        .mount("/d", Tree::empty().file("/exec/ops", OPS))
        .mount("/d/late", Tree::to_come("late", async move {
            timer.until(uptime_ns() + LATE).await;
            Ok(Tree::empty())
        }))
        .run(&["list"]);

    async move {
        purebin_run::first_failure(&[on_here, on_late, on_gone, listed]).await?;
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
        println!("   asked for all {}: {}", TREES.len(), times == TREES.len());
        println!("-- a directory a late tree is mounted in:");
        print(printed(listed).as_deref());
        println!("-- a tree that can't be had:");
        print(printed(on_gone).as_deref());
        Ok(())
    }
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
