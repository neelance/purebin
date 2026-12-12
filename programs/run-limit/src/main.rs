//! Kernel for a tool's limit on executions at once
//! (`Tool::max_executions`). `nap` (`user/nap.rs`) sleeps, then writes a
//! file; while it sleeps the kernel starts the next run that must execute.
//! There are two tools of it, one limited to two at once and one with room
//! for all, each with four runs that all execute (no cache). Their setup
//! puts them in `/work`, also a process that reuses an image set up for an
//! earlier run. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;

use purebin_graph::ExitCode;
use purebin_machine::{Kernel, Process, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree, Var};
use purebin_posix::{fd, mem, process, thread};
use purebin_run::{Tool, graph};

purebin_machine::entry!(setup);

const NAP: &[u8] = purebin_machine::include_aligned!("../bin/nap");

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let limited = Tool::new(k, "/bin/nap", &[], c_syscalls)
        .root(Tree::empty().dir("/work"))
        .files("/bin", Tree::empty().file("/nap", NAP))
        .max_executions(2);
    let free = Tool::new(k, "/bin/nap", &[], c_syscalls)
        .root(Tree::empty().dir("/work"))
        .files("/bin", Tree::empty().file("/nap", NAP))
        .max_executions(4);
    let mut codes: [&'static dyn ExitCode; 8] = [limited.run(&["a"], &[]); 8];
    for (i, name) in ["a", "b", "c", "d"].into_iter().enumerate() {
        codes[i] = limited.run(&[name], &[]);
        codes[4 + i] = free.run(&[name], &[]);
    }
    let all = graph::first_failure(&codes);
    purebin_run::task(async move {
        let status = purebin_run::wait(all).await;
        println!(
            "limited to 2: ran {}x, at most {} at once",
            limited.runs(),
            limited.most_at_once()
        );
        println!(
            "limited to 4: ran {}x, at most {} at once",
            free.runs(),
            free.most_at_once()
        );
        let in_work = |tool: &'static Tool| {
            ["a", "b", "c", "d"]
                .into_iter()
                .filter(|n| {
                    let out = tool.run(&[n], &[]).output().tree();
                    out.contains(&format!("/work/out/{n}"))
                })
                .count()
        };
        println!(
            "wrote in /work: {} and {} of 4",
            in_work(limited),
            in_work(free)
        );
        println!("exit {status}");
        status
    })
}

/// What `nap` (musl, stdio) calls.
fn c_syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    p.set_cwd(b"work");
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        NANOSLEEP => thread::nanosleep,
        OPENAT    => files.openat(),
        MKDIRAT   => files.mkdirat(),
    });
}
