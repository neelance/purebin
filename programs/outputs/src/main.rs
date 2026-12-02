//! Kernel for a tool's output: one program (`user/change.c`) changes its
//! input at `/` (appends to a file, deletes one, makes an empty
//! directory, a file in `/tmp`, its result in `/out`), run by three
//! tools whose filters keep different parts of its view at the end
//! (`Tool::keep`): what it wrote but `/tmp` (the default), everything
//! (the input with its changes: the deleted file simply isn't there),
//! and only what it wrote under `/out`. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::exit_code::ExitCode;
use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::fs::{Item, OutputEntry, Tree, Var};
use sys::run::{Run, Tool};

purebin::entry!(setup);

/// `run`'s output, one line per path.
fn show(name: &str, run: &'static Run) {
    println!("{name} (status {:?}):", run.status());
    for (path, item) in run.output().tree().walk() {
        match item {
            Item::Dir => println!("  {path}/"),
            Item::File { bytes, .. } => println!("  {path}: {:?}", core::str::from_utf8(&bytes).unwrap_or("?")),
            Item::Link(t) => println!("  {path} -> {}", core::str::from_utf8(&t).unwrap_or("?")),
        }
    }
}

fn setup(k: &mut Kernel) {
    let input = Tree::empty().file("/a.txt", b"a\n").file("/b.txt", b"b\n").file("/keep/c.txt", b"c\n").dir("/tmp").dir("/out");
    let input = purebin_timeline::Timeline::new(&[("the input", input)]);
    let tool = |k: &mut Kernel| Tool::new(k, "change", purebin::include_aligned!("../bin/change"), &["/"], c_syscalls);
    let written = tool(k).run(&["change"], &[input.into()]);
    let all = tool(k);
    all.keep(|_: &[u8], _: OutputEntry| true);
    let all = all.run(&["change"], &[input.into()]);
    let out = tool(k);
    out.keep(sys::fs::written_under(&["/out"]));
    let out = out.run(&["change"], &[input.into()]);
    k.exit_code(purebin::exit_code::phases(&[purebin::evaluate(purebin::exit_code::first_failure(&[written, all, out]))], move |_, _| {
        show("written, but /tmp (the default)", written);
        show("everything", all);
        show("written under /out", out);
        println!("/out alone: {:?}", out.output().at("/out").tree().walk().iter().map(|(p, _)| p.as_str()).collect::<alloc::vec::Vec<_>>());
    }));
}

/// What the C program here (musl) calls, of process `p`.
fn c_syscalls(p: &'static purebin::Process, fds: &'static sys::fd::Fds, files: &'static sys::fs::Files) {
    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        IOCTL             => sys::console::ioctl_not_a_tty,
        OPENAT            => files.openat(),
        UNLINKAT          => files.unlinkat(),
        MKDIRAT           => files.mkdirat(),
        WRITE             => fds.write(),
        CLOSE             => fds.close(),
        EXIT_GROUP        => sys::process::exit,
    });
}
