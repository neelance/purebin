//! Kernel for a tool whose executions continue a snapshot
//! (`Tool::snapshot`). `snap` (`user/snap.rs`) reads `/in/config`, starts a
//! helper thread waiting in `epoll_wait` on an eventfd, then reads its
//! run's entry from descriptor 3, where the snapshot is taken. Three runs
//! go over one input, the others waiting for the first's snapshot; then
//! the config changes. A third helper reads a file whose bytes come late
//! (`Late`), so the snapshot waits for that read to finish. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::future::poll_fn;
use core::str;
use core::task::{self, Waker};

use purebin_graph::ExitCode;
use purebin_machine::{Bytes, Kernel, Process, Subsystem, clock, hash, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Lost, Source, Tree, TreeBuilder, Var, fetched};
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
    let late: &'static Late = Box::leak(Box::new(Late {
        asked_at: Cell::new(None),
        wakers: RefCell::new(Vec::new()),
    }));
    purebin_machine::register_subsystem(late);
    let mut b = TreeBuilder::new();
    let bytes = poll_fn(move |cx| LateFetch(late).get(cx.waker()));
    b.file_fetched("/f", 1, hash::sha256(b"L"), fetched(bytes));
    let snap = Tool::new(k, "/bin/snap", &["/in"], syscalls)
        .files("/bin", Tree::empty().file("/snap", SNAP))
        .files("/late", b.finish())
        .snapshot(&[]);
    const ENTRIES: [(&str, &str); 3] = [("a", "/out/a"), ("b", "/out/b"), ("c", "/out/c")];
    let runs = ENTRIES.map(|(e, _)| snap.run(&[e], &[input.into()]));
    let all = graph::first_failure(&runs.map(|r| r as &'static dyn ExitCode));
    async move {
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
    }
}

/// How long after they're first asked for the late file's bytes come
/// (ns): well past the snapshot point (10 ms in).
const LATE_AFTER: u64 = 1_000_000_000;

/// The byte `L`, [`LATE_AFTER`] it's first asked for, from its poll then.
struct Late {
    asked_at: Cell<Option<u64>>,
    wakers: RefCell<Vec<Waker>>,
}

struct LateFetch(&'static Late);

impl LateFetch {
    fn get(&self, waker: &Waker) -> task::Poll<Result<Bytes, Lost>> {
        let l = self.0;
        let now = clock::uptime_ns();
        let asked = l.asked_at.get().unwrap_or(now);
        l.asked_at.set(Some(asked));
        if now >= asked + LATE_AFTER {
            return task::Poll::Ready(Ok(Bytes::from_static(b"L")));
        }
        let mut wakers = l.wakers.borrow_mut();
        if !wakers.iter().any(|w| w.will_wake(waker)) {
            wakers.push(waker.clone());
        }
        task::Poll::Pending
    }
}

impl Subsystem for Late {
    fn poll(&self) -> bool {
        if self.asked_at.get().is_some_and(|a| clock::uptime_ns() >= a + LATE_AFTER) {
            for w in core::mem::take(&mut *self.wakers.borrow_mut()) {
                w.wake();
            }
        }
        false
    }
    fn poll_at(&self) -> Option<u64> {
        let asked = self.asked_at.get()?;
        (!self.wakers.borrow().is_empty()).then_some(asked + LATE_AFTER)
    }
    fn keeps_alive(&self) -> bool {
        !self.wakers.borrow().is_empty()
    }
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
