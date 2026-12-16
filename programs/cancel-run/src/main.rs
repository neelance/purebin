//! Kernel for runs whose inputs change while they execute. Two runs of the
//! tool "join" (`bin/join`: reads `/src/a.txt`, sleeps 500 ms, reads
//! `/src/b.txt`, writes both to `/out.txt`), each on a source of its own.
//! While each sleeps, the harness edits its source.
//!
//! For one it edits the file the run has read (`a.txt`): its execution is
//! cancelled and the run executes again. For the other it edits the file
//! the run hasn't read yet (`b.txt`): the execution goes on, reading
//! `b.txt` as it was when it started. Once it ended, its result doesn't
//! hold for the source as it is, so the run executes again.
//!
//! A third run depends on a value (`Tool::depends_on`), which the harness
//! changes meanwhile: its execution is cancelled, though the program read
//! nothing that changed. See NOTES.md.

#![no_std]
#![no_main]

use alloc::boxed::Box;
use alloc::string::String;
use core::cell::{Cell, RefCell};

use purebin_graph::{Node, Step};
use purebin_machine::{Failure, Kernel, println};
use purebin_posix::fs::{Source, Tree, Var};
use purebin_posix::{fd, mem, process, thread};
use purebin_run::execution::State;
use purebin_run::{Run, Tool, Value, graph};

purebin_machine::entry!(setup);

/// The tool "join".
fn join(k: &mut Kernel) -> &'static Tool {
    Tool::new(k, "/bin/join", |p, fds, files| {
        process::startup(p);
        mem::heap(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            CLOCK_NANOSLEEP => thread::clock_nanosleep,
            NANOSLEEP       => thread::nanosleep,
            OPENAT          => files.openat(),
        });
    })
    .mount_read_only(
        "/bin",
        Tree::empty().file("/join", purebin_machine::include_aligned!("../bin/join")),
    )
}

/// A value a run depends on, changed by the harness.
struct Setting(RefCell<&'static str>);

impl Setting {
    fn set(&self, value: &'static str) {
        *self.0.borrow_mut() = value;
        purebin_machine::subsystem::changed();
    }
}

impl Node for Setting {
    fn ready(&self) -> bool {
        true
    }
}

impl Value for Setting {
    fn value(&self) -> Option<String> {
        Some(String::from(*self.0.borrow()))
    }
}

/// A goal that does `edit` once `run`'s first
/// execution has read `a.txt` (it said so) and sleeps: an edit while it
/// executes. Notes whether the execution runs on its inputs as they are
/// (`execution_ready`) before and right after the edit.
struct EditWhileRunning {
    run: &'static Run,
    edit: Box<dyn Fn()>,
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
        (self.edit)();
        self.ready.set((before, self.run.execution_ready()));
        self.done.set(true);
        Step::Moved
    }
}

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let v0 = Tree::empty()
        .file("/a.txt", b"a1\n")
        .file("/b.txt", b"b1\n");
    let (read, unread) = (Source::new(), Source::new());
    read.set(v0.clone());
    unread.set(v0.clone());
    let tool = join(k);
    let setting: &'static Setting = Box::leak(Box::new(Setting(RefCell::new("one"))));
    let (v1, v2) = (v0.file("/a.txt", b"a2\n"), v0.file("/b.txt", b"b2\n"));
    let edited = |run, what, edit: Box<dyn Fn()>| -> (&'static Run, &'static str, &'static EditWhileRunning) {
        let e = EditWhileRunning {
            run,
            edit,
            done: Cell::new(false),
            ready: Cell::new((false, false)),
        };
        (run, what, Box::leak(Box::new(e)))
    };
    let runs = [
        edited(
            tool.mount("/src", read).run(&[]),
            "a.txt (read) edited",
            Box::new(move || {
                read.set(v1.clone());
            }),
        ),
        edited(
            tool.mount("/src", unread).run(&[]),
            "b.txt (not read yet) edited",
            Box::new(move || {
                unread.set(v2.clone());
            }),
        ),
        edited(
            tool.mount("/src", v0).depends_on(setting).run(&[]),
            "the value it depends on changed",
            Box::new(|| setting.set("two")),
        ),
    ];
    for (_, _, e) in runs {
        graph::goal(e);
    }
    async move {
        purebin_run::first_failure(&runs.map(|(run, ..)| run)).await?;
        for (run, edit, e) in runs {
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
        Ok(())
    }
}

extern crate alloc;
