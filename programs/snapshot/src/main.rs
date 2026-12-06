//! Kernel for a tool whose executions continue a snapshot
//! (`Tool::snapshot`): `snap` (`user/snap.c`) reads `/in/config`, starts
//! a helper thread waiting in `epoll_wait` on an eventfd, then reads its
//! run's entry from descriptor 3, where the snapshot is taken. Three runs
//! over one input, one at a time; then the config changes. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Kernel, Process, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree, Var};
use purebin_run::Tool;

purebin_machine::entry!(setup);

const SNAP: &[u8] = purebin_machine::include_aligned!("../bin/snap");

fn setup(k: &mut Kernel) {
    let v0 = Tree::empty().file("/config", b"1");
    let v1 = v0.file("/config", b"2");
    let input = purebin_timeline::Timeline::new(&[("config 1", v0), ("config 2", v1)]);
    let snap = Tool::new(k, "/bin/snap", &["/in"], syscalls)
        .files("/bin", Tree::empty().file("/snap", SNAP))
        .snapshot(&[])
        .max_executions(1);
    const ENTRIES: [(&str, &str); 3] = [("a", "/out/a"), ("b", "/out/b"), ("c", "/out/c")];
    let runs = ENTRIES.map(|(e, _)| snap.run(&[e], &[input.into()]));
    let all =
        purebin_run::graph::first_failure(&runs.map(|r| r as &'static dyn purebin_graph::ExitCode));
    k.exit_code(purebin_run::evaluate(purebin_timeline::steps(
        all,
        input.len(),
        move |step, _| {
            for (run, (_, path)) in runs.iter().zip(ENTRIES) {
                let out = run.output().tree().read(path);
                println!(
                    "{}",
                    out.as_deref()
                        .and_then(|b| core::str::from_utf8(b).ok())
                        .unwrap_or("?")
                        .trim_end()
                );
            }
            let (taken, resumed) = snap.snapshots();
            println!(
                "executions {}: {taken} snapshots taken, {resumed} continued one",
                snap.runs()
            );
            if let Some(label) = input.next(step) {
                println!("-- {label}");
            }
        },
    )));
}

/// What `snap` (musl, pthreads, stdio) calls.
fn syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_posix::fd::io(p, fds);
    let poll = purebin_posix::poll::Poll::new(fds);
    poll.register_epoll(p);
    purebin_machine::syscalls!(p, {
        OPENAT         => files.openat(),
        MKDIRAT        => files.mkdirat(),
        EVENTFD2       => poll.eventfd2(),
        PIPE2          => fds.pipe2(),
        NANOSLEEP      => purebin_posix::thread::nanosleep,
        MPROTECT       => purebin_posix::ignore,
        RT_SIGPROCMASK => purebin_posix::signal::rt_sigprocmask_ignore,
        CLONE          => purebin_posix::thread::clone,
        FUTEX          => purebin_posix::thread::futex,
        EXIT           => purebin_posix::thread::exit_thread,
    });
}
