//! Kernel for a tree the harness edits (`purebin_posix::fs::Source`, a
//! variable holding trees, as a host directory is): two runs of a tool
//! copy `/a.txt` and `/b.txt`. An edit of a file a run read makes only
//! that run execute again; a file added where nothing was listed or
//! looked up makes none. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;

use purebin_machine::{Kernel, println};
use purebin_posix::fs::{Source, Var};
use purebin_run::{Run, Tool};

purebin_machine::entry!(setup);

/// What `run`'s output says.
fn out(run: &'static Run) -> String {
    run.output()
        .tree()
        .read("/copy.txt")
        .map_or(String::from("-"), |b| {
            String::from(String::from_utf8_lossy(&b).trim_end())
        })
}

fn setup(k: &mut Kernel) {
    let src = Source::new();
    src.file("/a.txt", b"a1\n").file("/b.txt", b"b1\n");
    let copy = Tool::new(k, "/bin/copy", &["/"], c_syscalls).files(
        "/bin",
        purebin_posix::fs::Tree::empty()
            .file("/copy", purebin_machine::include_aligned!("../bin/copy")),
    );
    let a = copy.run(&["/a.txt"], &[src.into()]);
    let b = copy.run(&["/b.txt"], &[src.into()]);
    let all = purebin_run::graph::first_failure(&[a, b]);
    k.exit_code(purebin_run::evaluate(purebin_timeline::steps(
        all,
        4,
        move |step, _| {
            println!(
                "   a: {} (executed {}x), b: {} (executed {}x)",
                out(a),
                a.executions(),
                out(b),
                b.executions()
            );
            let edit = match step {
                0 => {
                    src.file("/a.txt", b"a2\n");
                    "a.txt edited"
                }
                1 => {
                    src.file("/c.txt", b"c\n");
                    "c.txt added (nothing listed /)"
                }
                2 => {
                    src.file("/b.txt", b"b2\n");
                    "b.txt edited"
                }
                _ => return,
            };
            println!("-- {edit}");
        },
    )));
}

/// What the C program here (musl, stdio) calls, of process `p`.
fn c_syscalls(
    p: &'static purebin_machine::Process,
    fds: &'static purebin_posix::fd::Fds,
    files: &'static purebin_posix::fs::Files,
) {
    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_posix::fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT => files.openat(),
    });
}
