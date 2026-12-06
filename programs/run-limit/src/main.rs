//! Kernel for a tool's limit on executions at once
//! (`Tool::max_executions`): `nap` (`user/nap.c`) sleeps, then writes a
//! file; while it sleeps the kernel starts the next run that must
//! execute. Two tools of it, each with four runs (no cache: all
//! execute): one limited to two at once, one not. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Kernel, Process, println};
use purebin_posix::fs::{Files, Tree};
use purebin_run::Tool;

purebin_machine::entry!(setup);

const NAP: &[u8] = purebin_machine::include_aligned!("../bin/nap");

fn setup(k: &mut Kernel) {
    let limited = Tool::new(k, "/bin/nap", &[], c_syscalls)
        .files("/bin", Tree::empty().file("/nap", NAP))
        .max_executions(2);
    let free =
        Tool::new(k, "/bin/nap", &[], c_syscalls).files("/bin", Tree::empty().file("/nap", NAP));
    let mut codes: [&'static dyn purebin_graph::ExitCode; 8] = [limited.run(&["a"], &[]); 8];
    for (i, name) in ["a", "b", "c", "d"].into_iter().enumerate() {
        codes[i] = limited.run(&[name], &[]);
        codes[4 + i] = free.run(&[name], &[]);
    }
    let all = purebin_run::evaluate(purebin_run::graph::first_failure(&codes));
    k.exit_code(purebin_machine::exit_code::phases(
        &[all],
        move |_, status| {
            println!(
                "limited to 2: ran {}x, at most {} at once",
                limited.runs(),
                limited.most_at_once()
            );
            println!(
                "no limit: ran {}x, at most {} at once",
                free.runs(),
                free.most_at_once()
            );
            println!("exit {status}");
        },
    ));
}

/// What `nap` (musl, stdio) calls.
fn c_syscalls(p: &'static Process, fds: &'static purebin_posix::fd::Fds, files: &'static Files) {
    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_posix::fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        NANOSLEEP => purebin_posix::thread::nanosleep,
        OPENAT    => files.openat(),
        MKDIRAT   => files.mkdirat(),
    });
}
