//! Kernel for a tool whose executions continue a snapshot
//! (`Tool::start`). `snap` (`user/snap.rs`) reads `/in/config`, starts a
//! helper thread waiting in `epoll_wait` on an eventfd, then reads its
//! run's entry from descriptor 3, where the snapshot is taken. Four runs
//! go over one input (one on a stage that mounts more after `start`),
//! each a clone of the startup; then the config changes, to one with
//! which the startup exits before descriptor 3, and back. A third helper
//! reads a file whose bytes come late (a `clock::Timer`), so the snapshot
//! waits for that read to finish. See NOTES.md.

#![no_std]
#![no_main]

use core::str;

use futures_util::FutureExt;
use purebin_graph::ExitCode;
use purebin_machine::clock::{Timer, uptime_ns};
use purebin_machine::{Bytes, Kernel, Process, hash, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Source, Tree, TreeBuilder, Var};
use purebin_posix::poll::Poll;
use purebin_posix::{fd, mem, process, signal, thread};
use purebin_run::{Tool, graph};

purebin_machine::entry!(setup);

const SNAP: &[u8] = purebin_machine::include_aligned!("../bin/snap");

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let v0 = Tree::empty().file("/config", b"1");
    let v1 = v0.file("/config", b"2");
    let vx = v0.file("/config", b"x");
    let v3 = v0.file("/config", b"3");
    let input = Source::new();
    input.set(v0);
    let edits = [
        ("config 2", v1),
        ("config x: the startup exits", vx),
        ("config 3", v3),
    ];
    // `L`, LATE_AFTER it's first asked for.
    let timer = Timer::new();
    let bytes = async move {
        timer.until(uptime_ns() + LATE_AFTER).await;
        Ok(Bytes::from_static(b"L"))
    };
    let mut b = TreeBuilder::new();
    b.file_fetched("/f", 1, hash::sha256(b"L"), bytes.boxed_local().shared());
    let snap = Tool::new(k, "/bin/snap", syscalls)
        .mount("/in", input)
        .mount_read_only("/bin", Tree::empty().file("/snap", SNAP))
        .mount_read_only("/late", b.finish())
        .start(&[]);
    const ENTRIES: [(&str, &str); 4] =
        [("a", "/out/a"), ("b", "/out/b"), ("c", "/out/c"), ("d", "/out/d")];
    // d's stage mounts more after `start`: a clone in another program.
    let more = snap.mount_read_only("/more", Tree::empty().file("/m", b"m"));
    let runs = ENTRIES.map(|(e, _)| if e == "d" { more.run(&[e]) } else { snap.run(&[e]) });
    let all = graph::first_failure(&runs.map(|r| r as &'static dyn ExitCode));
    async move {
        let mut edits = edits.into_iter();
        loop {
            let status = purebin_run::wait(all).await;
            for (run, (e, path)) in runs.iter().zip(ENTRIES) {
                if let Some(status @ 1..) = run.status() {
                    println!("{e}: exit {status}");
                    continue;
                }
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
    }
}

/// How long after they're first asked for the late file's bytes come
/// (ns): well past the snapshot point (10 ms in).
const LATE_AFTER: u64 = 1_000_000_000;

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
