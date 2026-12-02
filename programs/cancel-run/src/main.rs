//! Kernel for runs whose inputs change while they execute. Two runs of
//! the tool "join" (`bin/join`: reads `/src/a.txt`, sleeps 50 ms, reads
//! `/src/b.txt`, writes both to `/out/out.txt`), each on a source of its
//! own. While each sleeps, the harness edits its source: for one the file
//! it has read (`a.txt`): its execution is cancelled and the run executes
//! again; for the other the file it hasn't read yet (`b.txt`): its
//! execution goes on (reading `b.txt` as it was when it started), and once
//! it ended its result doesn't hold for the source as it is, so the run
//! executes again. See NOTES.md.

#![no_std]
#![no_main]

use core::cell::Cell;

use purebin_machine::{Kernel, println};
use purebin_graph::{Node, Step};
use purebin_timeline::Timeline;
use purebin_posix::run::execution::State;
use purebin_posix::fs::{Tree, Var};
use purebin_posix::run::{Run, Tool};

purebin_machine::entry!(setup);

/// The tool "join"; its root is a scratch tree.
fn join(k: &mut Kernel) -> &'static Tool {
    Tool::new(k, "join", purebin_machine::include_aligned!("../bin/join"), &["/src"], |p, fds, files| {
        purebin_machine::syscalls!(p, {
            SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
            SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
            CLOCK_NANOSLEEP => purebin_posix::thread::clock_nanosleep,
            NANOSLEEP       => purebin_posix::thread::nanosleep,
            BRK             => purebin_posix::mem::brk,
            MMAP            => purebin_posix::mem::mmap,
            MUNMAP          => purebin_posix::mem::munmap,
            OPENAT          => files.openat(),
            READ            => fds.read(),
            READV           => fds.readv(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            LSEEK           => fds.lseek(),
            CLOSE           => fds.close(),
            IOCTL           => purebin_posix::console::ioctl_not_a_tty,
            EXIT_GROUP      => purebin_posix::process::exit,
        });
    })
}

/// Moves `src` to its next version once `run`'s first execution has read
/// `a.txt` (it said so) and sleeps: an edit while it executes. A goal.
/// Notes whether the execution runs on its inputs as they are
/// (`execution_ready`) before and right after the edit.
struct EditWhileRunning {
    run: &'static Run,
    src: &'static Timeline,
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
        self.src.next(0);
        self.ready.set((before, self.run.execution_ready()));
        self.done.set(true);
        Step::Moved
    }
}

fn setup(k: &mut Kernel) {
    let v0 = Tree::empty().file("/a.txt", b"a1\n").file("/b.txt", b"b1\n");
    let read = Timeline::new(&[("the first", v0.clone()), ("a.txt edited", v0.file("/a.txt", b"a2\n"))]);
    let unread = Timeline::new(&[("the first", v0.clone()), ("b.txt edited", v0.file("/b.txt", b"b2\n"))]);
    let tool = join(k);
    let runs = [(tool.run(&["join"], &[read.into()]), read, "a.txt (read) edited"), (tool.run(&["join"], &[unread.into()]), unread, "b.txt (not read yet) edited")];
    let edits = runs.map(|(run, src, _)| -> &'static EditWhileRunning { alloc::boxed::Box::leak(alloc::boxed::Box::new(EditWhileRunning { run, src, done: Cell::new(false), ready: Cell::new((false, false)) })) });
    for e in edits {
        purebin_posix::graph::goal(e);
    }
    let both = purebin_posix::graph::first_failure(&[runs[0].0, runs[1].0]);
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(both)], move |_, _| {
        for ((run, _, edit), e) in runs.iter().zip(edits) {
            let out = run.output().tree().read("/out/out.txt").map(|b| alloc::string::String::from_utf8_lossy(&b[..]).replace('\n', " ")).unwrap_or_default();
            let (before, after) = e.ready.get();
            println!("{edit}: execution ready before the edit {before}, after {after}; executed {}x, {} cancelled; out.txt: {}", run.executions(), run.cancels(), out.trim_end());
        }
    }));
}

extern crate alloc;
