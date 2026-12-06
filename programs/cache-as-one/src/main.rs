//! Kernel for an input cached as one (`fs::cache_as_one`): `copy`
//! (`cache-hits`' binary: `/src/in.txt` to `/copy.txt`) run by two tools
//! over the same input at `/src`, one of them caching it as one. Then a
//! file neither reads (`/src/other.txt`) changes: the plain run's result
//! stands, the other executes again (it read all of `/src`). See
//! NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Kernel, println};
use purebin_posix::fs::Tree;
use purebin_run::{Run, Tool};

purebin_machine::entry!(setup);

const COPY: &[u8] = purebin_machine::include_aligned!("../bin/copy");

fn setup(k: &mut Kernel) {
    let v0 = Tree::empty()
        .file("/in.txt", b"in\n")
        .file("/other.txt", b"other\n");
    let v1 = v0.file("/other.txt", b"other, edited\n");
    let input = purebin_timeline::Timeline::new(&[
        ("the input", v0),
        ("/other.txt edited (neither reads it)", v1),
    ]);
    let plain = Tool::new(k, "/bin/copy", &["/src"], c_syscalls)
        .files("/bin", Tree::empty().file("/copy", COPY));
    let as_one = Tool::new(k, "/bin/copy", &["/src"], c_syscalls)
        .files("/bin", Tree::empty().file("/copy", COPY));
    let a = plain.run(&[], &[input.into()]);
    let b = as_one.run(&[], &[purebin_posix::fs::cache_as_one(input).into()]);
    let both = purebin_run::graph::first_failure(&[a, b]);
    k.exit_code(purebin_run::evaluate(purebin_timeline::steps(
        both,
        input.len(),
        move |step, _| {
            if step == 0 {
                show("plain", a);
                show("cached as one", b);
            }
            println!(
                "executions: plain {}, cached as one {}",
                a.executions(),
                b.executions()
            );
            if let Some(label) = input.next(step) {
                println!("-- {label}");
            }
        },
    )));
}

/// What `run` read of `/src` (the binary's reads, under `/bin`, left out).
fn show(name: &str, run: &'static Run) {
    println!("{name} read:");
    for line in run.last_reads().iter().filter(|l| l.starts_with("/src")) {
        println!("  {line}");
    }
}

/// What `copy` (musl, stdio) calls.
fn c_syscalls(
    p: &'static purebin_machine::Process,
    fds: &'static purebin_posix::fd::Fds,
    files: &'static purebin_posix::fs::Files,
) {
    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_posix::fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        NANOSLEEP => purebin_posix::thread::nanosleep,
        OPENAT    => files.openat(),
    });
}
