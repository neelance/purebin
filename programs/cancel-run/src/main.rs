//! Kernel for runs whose inputs change while they execute. Two runs of the
//! tool "join" (`bin/join`: reads `/src/a.txt`, sleeps 500 ms, reads
//! `/src/b.txt`, writes both to `/out.txt`), each on a source of its own.
//! While each sleeps, the harness edits its source.
//!
//! For one it edits the file the run has read (`a.txt`): its execution is
//! cancelled and the run executes again. For the other it edits the file
//! the run hasn't read yet (`b.txt`): the execution goes on, reading
//! `b.txt` as it was when it started. Once it ended, its result doesn't
//! hold for the source as it is, so the run executes again. See NOTES.md.

#![no_std]
#![no_main]

use alloc::boxed::Box;
use alloc::string::String;
use core::cell::Cell;

use purebin_graph::{Node, Step};
use purebin_machine::{Kernel, println};
use purebin_posix::fs::{Source, Tree, Var};
use purebin_posix::{fd, mem, process, thread};
use purebin_run::execution::State;
use purebin_run::{Run, Tool, graph};

purebin_machine::entry!(setup);

/// The tool "join".
fn join(k: &mut Kernel) -> &'static Tool {
    Tool::new(k, "/bin/join", &["/src"], |p, fds, files| {
        process::startup(p);
        mem::heap(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            CLOCK_NANOSLEEP => thread::clock_nanosleep,
            NANOSLEEP       => thread::nanosleep,
            OPENAT          => files.openat(),
        });
    })
    .files(
        "/bin",
        Tree::empty().file("/join", purebin_machine::include_aligned!("../bin/join")),
    )
}

/// A goal that sets `src` to `next` once `run`'s first
/// execution has read `a.txt` (it said so) and sleeps: an edit while it
/// executes. Notes whether the execution runs on its inputs as they are
/// (`execution_ready`) before and right after the edit.
struct EditWhileRunning {
    run: &'static Run,
    src: &'static Source,
    next: Tree,
    done: Cell<bool>,
    ready: Cell<(bool, bool)>,
}

impl Node for EditWhileRunning {
    fn ready(&self) -> bool {
        self.done.get()
    }
    fn advance(&self) -> Step {
        let e = self.run.last_execution();
        if e.state != State::Running || !e.terminal.windows(6).any(|w| w == b"read a") {
            return Step::Waits;
        }
        let before = self.run.execution_ready();
        self.src.set(self.next.clone());
        self.ready.set((before, self.run.execution_ready()));
        self.done.set(true);
        Step::Moved
    }
}

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let v0 = Tree::empty()
        .file("/a.txt", b"a1\n")
        .file("/b.txt", b"b1\n");
    let (read, unread) = (Source::new(), Source::new());
    read.set(v0.clone());
    unread.set(v0.clone());
    let tool = join(k);
    let runs = [
        (
            tool.run(&[], &[read.into()]),
            read,
            v0.file("/a.txt", b"a2\n"),
            "a.txt (read) edited",
        ),
        (
            tool.run(&[], &[unread.into()]),
            unread,
            v0.file("/b.txt", b"b2\n"),
            "b.txt (not read yet) edited",
        ),
    ];
    let edits = runs
        .clone()
        .map(|(run, src, next, _)| -> &'static EditWhileRunning {
            Box::leak(Box::new(EditWhileRunning {
                run,
                src,
                next,
                done: Cell::new(false),
                ready: Cell::new((false, false)),
            }))
        });
    for e in edits {
        graph::goal(e);
    }
    let both = graph::first_failure(&[runs[0].0, runs[1].0]);
    purebin_run::task(async move {
        let status = purebin_run::wait(both).await;
        for ((run, _, _, edit), e) in runs.iter().zip(edits) {
            let out = run
                .output()
                .tree()
                .read("/out.txt")
                .map(|b| String::from_utf8_lossy(&b[..]).replace('\n', " "))
                .unwrap_or_default();
            let (before, after) = e.ready.get();
            println!(
                "{edit}: execution ready before the edit {before}, after {after}; executed {}x, {} cancelled; out.txt: {}",
                run.executions(),
                run.cancels(),
                out.trim_end()
            );
        }
        status
    })
}

extern crate alloc;
