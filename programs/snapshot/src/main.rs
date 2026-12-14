//! Kernel for a tool whose executions continue a snapshot
//! (`Tool::start`). `snap` (`user/snap.rs`) reads `/in/config`, starts a
//! helper thread waiting in `epoll_wait` on an eventfd, then reads its
//! run's entry from descriptor 3, where the snapshot is taken. Four runs
//! go over one input (one on a stage that mounts more after `start`),
//! each a clone of the startup; then the config changes, to one with
//! which the startup exits before descriptor 3, to one with which it
//! writes its log and exits with 0, to one with which it can't be
//! stopped, and back. Every startup writes a log before the snapshot
//! point that each clone goes on writing. Last, a map whose runs let go of their
//! startup when its entries go. A third helper
//! reads a file whose bytes come late (a `clock::Timer`), so the snapshot
//! waits for that read to finish. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use core::str;

use futures_util::FutureExt;
use purebin_machine::clock::{Timer, uptime_ns};
use purebin_machine::{Bytes, Failure, Kernel, Process, hash, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Source, Tree, TreeBuilder, Var};
use purebin_posix::poll::Poll;
use purebin_posix::{fd, mem, process, signal, thread};
use purebin_map::Map;
use purebin_run::Tool;

purebin_machine::entry!(setup);

const SNAP: &[u8] = purebin_machine::include_aligned!("../bin/snap");

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let v0 = Tree::empty().file("/config", b"1");
    let v1 = v0.file("/config", b"2");
    let vx = v0.file("/config", b"x");
    let vw = v0.file("/config", b"w");
    let vk = v0.file("/config", b"k");
    let vo = v0.file("/config", b"o");
    let v3 = v0.file("/config", b"3");
    let input = Source::new();
    input.set(v0);
    let edits = [
        ("config 2", v1),
        ("config x: the startup exits", vx),
        ("config w: the startup writes its log and exits with 0", vw),
        ("config o: the startup can't be stopped", vo),
        ("config k: the startup crashes", vk),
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
    const ENTRIES: [(&str, &str); 5] = [
        ("a", "/out/a"),
        ("b", "/out/b"),
        ("c", "/out/c"),
        ("d", "/out/d"),
        ("e", "/out/e"),
    ];
    // d's stage mounts more after `start`: a clone in another program.
    let more = snap.mount_read_only("/more", Tree::empty().file("/m", b"m"));
    // e's continues a startup of its own, which continues snap's.
    let nested = snap.start(&["+n"]);
    let runs = ENTRIES.map(|(e, _)| match e {
        "d" => more.run(&[e]),
        "e" => nested.run(&[e]),
        _ => snap.run(&[e]),
    });
    // A map's runs, of a startup of their own: the items go, and with
    // them the runs and their startup; one comes back, and so does it.
    let entries = Source::new();
    let mapped = Tool::new(k, "/bin/snap", syscalls)
        .mount("/in", Tree::empty().file("/config", b"m"))
        .mount_read_only("/bin", Tree::empty().file("/snap", SNAP))
        .start(&[]);
    let map = Map::new("entries", entries, move |tree| {
        tree.files()
            .into_iter()
            .filter_map(|p| String::from_utf8(p).ok())
            .map(|p| mapped.run(&[p.trim_start_matches('/')]).into())
            .collect()
    });
    let two = Tree::empty().file("/a", b"").file("/b", b"");
    let rounds = [
        ("entries a and b", two.clone()),
        ("no entries", Tree::empty()),
        ("entry a again", two.remove("/b")),
    ];
    async move {
        let mut edits = edits.into_iter();
        let mut status;
        loop {
            status = purebin_run::first_failure(&runs).await;
            // Each run waited for: `all` is known at the first failure,
            // maybe before the runs after it are.
            for (run, (e, path)) in runs.iter().zip(ENTRIES) {
                if let Err(f) = purebin_run::wait(*run).await {
                    println!("{e}: exit {}", f.get());
                    continue;
                }
                let tree = run.output().tree();
                let out = tree.read(path);
                println!(
                    "{}",
                    out.as_deref()
                        .and_then(|b| str::from_utf8(b).ok())
                        .unwrap_or(&alloc::format!("{e}: no file"))
                        .trim_end()
                );
                // What the startups wrote, then this run's line.
                if let Some(log) = tree.read("/out/log").filter(|_| matches!(e, "a" | "e")) {
                    let log = str::from_utf8(&log).unwrap_or("?").trim_end();
                    println!("  {e}'s log: {}", log.replace('\n', " / "));
                }
            }
            let (taken, resumed) = snap.snapshots();
            println!(
                "executions {}: {taken} snapshots taken, {resumed} continued one",
                snap.runs()
            );
            let Some((label, tree)) = edits.next() else {
                break;
            };
            input.set(tree);
            println!("-- {label}");
        }
        for (label, tree) in rounds {
            entries.set(tree);
            println!("-- map: {label}");
            let tree = purebin_run::tree(map.reader()).await;
            if tree.is_none() {
                status = status.and(Err(Failure::code(1)));
            }
            let tree = tree.unwrap_or_else(Tree::empty);
            for entry in ["a", "b"] {
                if let Some(out) = tree.read(&alloc::format!("/out/{entry}")) {
                    println!("{}", str::from_utf8(&out).unwrap_or("?").trim_end());
                }
            }
            let (taken, resumed) = mapped.snapshots();
            println!("{taken} snapshots taken, {resumed} continued one");
        }
        status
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
        FCNTL          => fds.fcntl(),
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
