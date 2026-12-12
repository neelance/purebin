//! Kernel for the action cache's keys and hits: three parts, one after
//! another (`purebin_run::task`), each with its own
//! tools. See NOTES.md.
//!
//! 1. Two tools with the same binary (`copy`): `a` and `b` have the same
//!    arguments and inputs, but each executes, since a run's key holds its
//!    tool's position (another tool's setup could differ). `c` mounts
//!    `b`'s output; an edit of their input reaches all three.
//! 2. Runs of the tool "echo" that differ only in their arguments, `one`
//!    and `two`, with nothing else to read. Arguments are part of what a
//!    run does, so the second must execute, not be the first one's cache
//!    hit.
//! 3. A labelled tool's key. Records of a tool keyed by a label
//!    (`Tool::identity`) stand for any kernel, so they must hold what the
//!    kernel image held for it: its root (`Tool::root`) and its own files
//!    (its binary). Four tools of one label, as four kernels would have
//!    them: `a` executes; `b`, the same, waits for it and hits; `c` has
//!    another `/etc/conf.txt` in its root and `d` another binary (which
//!    writes "v2 " first), and both miss. Labelled records are kept across
//!    tests, so whether a run executed or hit depends on earlier ones. The
//!    output is each run's result, which a record of another's would get
//!    wrong.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use core::future::Future;
use core::str;

use purebin_graph::ExitCode;
use purebin_machine::{Kernel, Process, println};
use purebin_net::Net;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree, Var};
use purebin_posix::{fd, mem, process, thread};
use purebin_run::{Run, Tool, graph, wait};
use purebin_timeline::Timeline;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs();
    println!("== two tools, then their input edited");
    let hits = hits(k);
    let (argv, argv_report) = argv(k);
    let (labelled, labelled_report) = labelled(k);
    // Each part's report once it's done, before the next starts.
    k.exit_code(purebin_run::task(async move {
        hits.await;
        println!("== runs that differ only in their arguments");
        wait(argv).await;
        argv_report();
        println!("== a labelled tool's key");
        let status = wait(labelled).await;
        labelled_report();
        status
    }));
}

/// Part 1: `a` and `b`, the same run of two tools with the same binary
/// (`copy`), and `c`, a run mounting `b`'s output, over two versions of
/// `/src`.
fn hits(k: &mut Kernel) -> impl Future<Output = u32> + 'static {
    let v0 = Tree::empty().file("/in.txt", b"one\n");
    let src = Timeline::new(&[
        ("the first", v0.clone()),
        ("/src/in.txt edited", v0.file("/in.txt", b"two\n")),
    ]);
    // a and b each execute: another tool's records aren't theirs, even
    // with the same binary, arguments and inputs.
    let a = copy(k).run(&[], &[src.into()]);
    let b = copy(k).run(&[], &[src.into()]);
    // c mounts b's output, so it executes once b has it.
    let c = show(k).run(&[], &[src.into(), b.output().into()]);
    // a's, b's and c's statuses, observed for each version of /src. For
    // the second, a and b decide again (the code is unknown until they
    // have), and c executes again with b's new output.
    let ran = graph::first_failure(&[a, b, c]);
    async move {
        loop {
            let status = wait(ran).await;
            let Some(label) = src.advance() else {
                println!(
                    "a: ran {}x, {} cache hits; b: ran {}x, {} cache hits",
                    a.executions(),
                    a.hits(),
                    b.executions(),
                    b.hits()
                );
                return status;
            };
            println!("-- {label}");
        }
    }
}

/// The tool `show` (`user/show.rs`), which shows what `/b/copy.txt` says.
fn show(k: &mut Kernel) -> &'static Tool {
    Tool::new(k, "/bin/show", &["/src", "/b"], c_syscalls).files(
        "/bin",
        Tree::empty().file("/show", purebin_machine::include_aligned!("../bin/show")),
    )
}

/// The tool "copy" (`user/copy.rs`) copies `/src/in.txt` to `/copy.txt`
/// after a 50 ms sleep, so the scheduler takes steps while an execution
/// of it is in flight.
fn copy(k: &mut Kernel) -> &'static Tool {
    Tool::new(k, "/bin/copy", &["/src"], c_syscalls).files(
        "/bin",
        Tree::empty().file("/copy", purebin_machine::include_aligned!("../bin/copy")),
    )
}

/// Part 2: runs of the tool "echo" (`user/echo.rs`, which writes its
/// argument into `/said.txt`) with argv `one` and `two`, and their report.
fn argv(k: &mut Kernel) -> (&'static dyn ExitCode, impl Fn() + 'static) {
    let echo = Tool::new(k, "/bin/echo", &[], c_syscalls).files(
        "/bin",
        Tree::empty().file("/echo", purebin_machine::include_aligned!("../bin/echo")),
    );
    let a = echo.run(&["one"], &[]);
    let b = echo.run(&["two"], &[]);
    let ran = graph::first_failure(&[a, b]);
    (ran, move || {
        let said = b.output().tree().read("/said.txt");
        let said = said.as_deref().unwrap_or(b"(nothing)\n");
        println!("b said: {}", str::from_utf8(said).unwrap_or("?").trim_end());
        println!(
            "a: ran {}x, {} cache hits; b: ran {}x, {} cache hits",
            a.executions(),
            a.hits(),
            b.executions(),
            b.hits()
        );
    })
}

/// Part 3: four labelled tools "conf", and their report.
fn labelled(k: &mut Kernel) -> (&'static dyn ExitCode, impl Fn() + 'static) {
    let elf = purebin_machine::include_aligned!("../bin/conf");
    let a = conf(k, elf, b"one\n");
    let b = conf(k, elf, b"one\n");
    let c = conf(k, elf, b"two\n");
    let d = conf(
        k,
        purebin_machine::include_aligned!("../bin/conf2"),
        b"one\n",
    );
    let all = graph::first_failure(&[a, b, c, d]);
    (all, move || {
        for (name, run, what) in [
            ("a", a, "the first"),
            ("b", b, "the same"),
            ("c", c, "another /etc/conf.txt"),
            ("d", d, "another binary"),
        ] {
            let out = run
                .output()
                .tree()
                .read("/conf.txt")
                .map(|b| String::from_utf8_lossy(&b[..]).trim_end().into())
                .unwrap_or(String::from("-"));
            println!("{name} ({what}): status {:?}, out: {out}", run.status());
        }
    })
}

/// A run of the tool "conf", labelled "conf 3": `elf` copies
/// `/etc/conf.txt`, which is `conf` in its root, to `/conf.txt`.
fn conf(k: &mut Kernel, elf: &'static [u8], conf: &'static [u8]) -> &'static Run {
    let tool =
        Tool::new(k, "/bin/conf", &[], c_syscalls).files("/bin", Tree::empty().file("/conf", elf));
    tool.root(Tree::empty().file("/etc/conf.txt", conf))
        .identity("conf 3");
    tool.run(&[], &[])
}

/// What the programs here (musl, stdio) call.
fn c_syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        CLOCK_NANOSLEEP => thread::clock_nanosleep,
        NANOSLEEP       => thread::nanosleep,
        OPENAT          => files.openat(),
    });
}
