//! Kernel for a tool whose executions continue a snapshot
//! (`Tool::snapshot`). `snap` (`user/snap.rs`) reads `/in/config`, starts a
//! helper thread waiting in `epoll_wait` on an eventfd, then reads its
//! run's entry from descriptor 3, where the snapshot is taken. Three runs
//! go over one input, the others waiting for the first's snapshot; then
//! the config changes. See
//! NOTES.md.

#![no_std]
#![no_main]

use core::str;

use purebin_graph::ExitCode;
use purebin_machine::{Kernel, Process, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Source, Tree, Var};
use purebin_posix::poll::Poll;
use purebin_posix::{fd, mem, process, signal, thread};
use purebin_run::{Tool, graph};

purebin_machine::entry!(setup);

const SNAP: &[u8] = purebin_machine::include_aligned!("../bin/snap");

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let v0 = Tree::empty().file("/config", b"1");
    let v1 = v0.file("/config", b"2");
    let input = Source::new();
    input.set(v0);
    let edits = [("config 2", v1)];
    let snap = Tool::new(k, "/bin/snap", &["/in"], syscalls)
        .files("/bin", Tree::empty().file("/snap", SNAP))
        .snapshot(&[]);
    const ENTRIES: [(&str, &str); 3] = [("a", "/out/a"), ("b", "/out/b"), ("c", "/out/c")];
    let runs = ENTRIES.map(|(e, _)| snap.run(&[e], &[input.into()]));
    let all = graph::first_failure(&runs.map(|r| r as &'static dyn ExitCode));
    purebin_run::task(async move {
        let mut edits = edits.into_iter();
        loop {
            let status = purebin_run::wait(all).await;
            for (run, (_, path)) in runs.iter().zip(ENTRIES) {
                let out = run.output().tree().read(path);
                println!(
                    "{}",
                    out.as_deref()
                        .and_then(|b| str::from_utf8(b).ok())
                        .unwrap_or("?")
                        .trim_end()
                );
            }
            let (taken, resumed) = snap.snapshots();
            println!(
                "executions {}: {taken} snapshots taken, {resumed} continued one",
                snap.runs()
            );
            let Some((label, tree)) = edits.next() else {
                return status;
            };
            input.set(tree);
            println!("-- {label}");
        }
    })
}

/// What `snap` (musl, pthreads, stdio) calls.
fn syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    let poll = Poll::new(fds);
    poll.register_epoll(p);
    purebin_machine::syscalls!(p, {
        OPENAT         => files.openat(),
        MKDIRAT        => files.mkdirat(),
        EVENTFD2       => poll.eventfd2(),
        PIPE2          => fds.pipe2(),
        NANOSLEEP      => thread::nanosleep,
        MPROTECT       => purebin_posix::ignore,
        RT_SIGPROCMASK => signal::rt_sigprocmask_ignore,
        CLONE          => thread::clone,
        FUTEX          => thread::futex,
        EXIT           => thread::exit_thread,
    });
}
