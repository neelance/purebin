//! Kernel for runs kept up to date. Two runs copy `/in.txt` of a source
//! each: `kept` is served with `purebin_run::keep`, `waited` only waited
//! for. Once both have results, both sources change: only the kept run
//! executes again, and it stays needed. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;

use purebin_machine::{Failure, Kernel, Process, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Source, Tree, Var};
use purebin_posix::{fd, mem, process};
use purebin_run::{Run, Tool};

purebin_machine::entry!(setup);

/// What `run`'s output says, how often it executed, and whether the
/// kernel's goals still need it.
fn show(name: &str, run: &'static Run) {
    let out = run
        .output()
        .tree()
        .read("/in.txt")
        .map(|b| String::from_utf8_lossy(&b[..]).trim_end().into())
        .unwrap_or(String::from("-"));
    let mut needed = false;
    purebin_run::graph::needed(&mut |n| {
        needed |= purebin_graph::address(n) == purebin_graph::address(run)
    });
    println!("{name}: executed {}x, output {out}, needed {needed}", run.executions());
}

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let copy = Tool::new(k, "/bin/copy", c_syscalls).mount_read_only(
        "/bin",
        Tree::empty().file("/copy", purebin_machine::include_aligned!("../../last-ready/bin/copy")),
    );
    let one = Tree::empty().file("/in.txt", b"one\n");
    let two = Tree::empty().file("/in.txt", b"two\n");
    let (kept_in, waited_in) = (Source::new(), Source::new());
    kept_in.set(one.clone());
    waited_in.set(one);
    let kept = copy.mount("/", kept_in).run(&["/in.txt"]);
    let waited = copy.mount("/", waited_in).run(&["/in.txt"]);
    k.serve(purebin_run::keep(Box::new([kept])));
    async move {
        purebin_run::first_failure(&[kept, waited]).await?;
        show("kept", kept);
        show("waited", waited);
        kept_in.set(two.clone());
        waited_in.set(two);
        println!("-- both inputs changed");
        // A step that moves nothing: the kept run, a goal, has started
        // again by then, the waited one hasn't.
        purebin_run::until(Box::new([])).await;
        println!("kept: executed {}x", kept.executions());
        println!("waited: executed {}x", waited.executions());
        // Waiting for the kept run's result drops that wait's goal, not
        // the kept one: it's still needed.
        purebin_run::wait(kept).await?;
        show("kept", kept);
        show("waited", waited);
        Ok(())
    }
}

/// What the program here (musl, stdio) calls.
fn c_syscalls(p: &Process, fds: &'static Fds, files: &'static Files) {
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT => files.openat(),
    });
}
