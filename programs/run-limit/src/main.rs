//! Kernel for a tool's limit on executions at once
//! (`Tool::max_executions`). `nap` (`user/nap.rs`) sleeps, then writes a
//! file; while it sleeps the kernel starts the next run that must execute.
//! There are two tools of it, one limited to two at once (two of its runs
//! are of a stage made from it) and one with room for all, each with four
//! runs that all execute (no cache). Their setup puts them in `/work`, also
//! a process that reuses an image set up for an earlier run. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use purebin_machine::thread::OnWake;
use purebin_machine::{Failure, Kernel, Process, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree, Var};
use purebin_posix::{fd, mem, process, thread};
use purebin_run::{Run, Tool};

purebin_machine::entry!(setup);

const NAP: &[u8] = purebin_machine::include_aligned!("../bin/nap");

/// The runs of each tool: the second one's limit.
const ALL: usize = 4;

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let limited = Tool::new(k, "/bin/nap", sleeping)
        .mount("/", Tree::empty().dir("/work"))
        .mount_read_only("/bin", Tree::empty().file("/nap", NAP))
        .max_executions(2);
    let free = Tool::new(k, "/bin/nap", meeting)
        .mount("/", Tree::empty().dir("/work"))
        .mount_read_only("/bin", Tree::empty().file("/nap", NAP))
        .max_executions(ALL);
    // A stage made from it, under the same limit.
    let below = limited.named("nap below");
    let limited_runs = [
        limited.run(&["a"]),
        limited.run(&["b"]),
        below.run(&["c"]),
        below.run(&["d"]),
    ];
    let mut codes = [limited_runs[0]; 8];
    for (i, name) in ["a", "b", "c", "d"].into_iter().enumerate() {
        codes[i] = limited_runs[i];
        codes[4 + i] = free.run(&[name]);
    }
    async move {
        let status = purebin_run::first_failure(&codes).await;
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
        let in_work = |runs: &[&'static Run]| {
            ["a", "b", "c", "d"]
                .into_iter()
                .zip(runs)
                .filter(|(n, run)| run.output().tree().contains(format!("/work/out/{n}")))
                .count()
        };
        println!(
            "wrote in /work: {} and {} of 4",
            in_work(&codes[..ALL]),
            in_work(&codes[ALL..])
        );
        println!("exit {}", purebin_machine::exit::code(status));
        status
    }
}

/// The limited tool's `nap` sleeps for real, so a run started over the
/// limit meanwhile would count.
fn sleeping(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    c_syscalls(p, fds, files);
    purebin_machine::syscalls!(p, { NANOSLEEP => thread::nanosleep });
}

/// The other's sleeps until every run of it does.
fn meeting(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    c_syscalls(p, fds, files);
    purebin_machine::syscalls!(p, { NANOSLEEP => until_all_sleep });
}

purebin_machine::handler! {
    /// `nanosleep`, until all [`ALL`] runs called it, however long
    /// starting them takes. Started fewer at once, they deadlock.
    fn until_all_sleep(ctx) -> SysResult {
        static ASLEEP: AtomicUsize = AtomicUsize::new(0);
        let key = purebin_machine::thread::Object::of(&ASLEEP);
        if ASLEEP.fetch_add(1, Relaxed) + 1 == ALL {
            purebin_machine::thread::wake(key, usize::MAX);
        } else {
            ctx.block(key, None, OnWake::Return(0));
        }
        Ok(0)
    }
}

/// What `nap` (musl, stdio) calls, but for its sleep.
fn c_syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    p.set_cwd(b"work");
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT  => files.openat(),
        MKDIRAT => files.mkdirat(),
    });
}
