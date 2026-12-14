//! Kernel for an input cached as one (`fs::cache_as_one`): `copy`
//! (`cache-hits`' binary, copying `/src/in.txt` to `/copy.txt`) is run by
//! two tools over the same input at `/src`, one of them caching it as one.
//! Then a file neither reads (`/src/other.txt`) changes. The plain run's
//! result stands; the other executes again, because it read all of
//! `/src`. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel, Process, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Source, Tree};
use purebin_posix::{fd, fs, mem, process, thread};
use purebin_run::{Run, Tool};

purebin_machine::entry!(setup);

const COPY: &[u8] = purebin_machine::include_aligned!("../../cache-hits/bin/copy");

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let v0 = Tree::empty()
        .file("/in.txt", b"in\n")
        .file("/other.txt", b"other\n");
    let v1 = v0.file("/other.txt", b"other, edited\n");
    let input = Source::new();
    input.set(v0);
    let edits = [("/other.txt edited (neither reads it)", v1)];
    let a = Tool::new(k, "/bin/copy", c_syscalls)
        .mount("/src", input)
        .mount_read_only("/bin", Tree::empty().file("/copy", COPY))
        .run(&[]);
    let b = Tool::new(k, "/bin/copy", c_syscalls)
        .mount("/src", fs::cache_as_one(input))
        .mount_read_only("/bin", Tree::empty().file("/copy", COPY))
        .run(&[]);
    let both = [a, b];
    async move {
        let mut edits = edits.into_iter();
        let mut step = 0;
        loop {
            let status = purebin_run::first_failure(&both).await;
            if step == 0 {
                show("plain", a);
                show("cached as one", b);
            }
            println!(
                "executions: plain {}, cached as one {}",
                a.executions(),
                b.executions()
            );
            let Some((label, tree)) = edits.next() else {
                return status;
            };
            input.set(tree);
            println!("-- {label}");
            step += 1;
        }
    }
}

/// Prints what `run` read of `/src`, leaving out the binary's reads under
/// `/bin`.
fn show(name: &str, run: &'static Run) {
    println!("{name} read:");
    for line in run.last_reads().iter().filter(|l| l.starts_with("/src")) {
        println!("  {line}");
    }
}

/// What `copy` (musl, stdio) calls.
fn c_syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        NANOSLEEP => thread::nanosleep,
        OPENAT    => files.openat(),
    });
}
