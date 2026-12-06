//! Kernel for the action cache's keys and hits: three parts, one after
//! another (`purebin_machine::exit_code::phases`), each with its own tools. See
//! NOTES.md.
//!
//! 1. Two tools with the same binary (`copy`): `a` and `b` have the same
//!    arguments and inputs, but each executes, since a run's key holds its
//!    tool's position (another tool's setup could differ). `c` mounts
//!    `b`'s output; an edit of their input reaches all three.
//! 2. Runs of a tool that differ only in their arguments: runs of the tool
//!    "echo" with argv `one` and `two` and nothing else to read.
//!    Arguments are part of what a run does, so the second must execute,
//!    not be the first one's cache hit.
//! 3. A labelled tool's key: records of a tool keyed by a label
//!    (`Tool::identity`) stand for any kernel, so what the kernel image
//!    held for it must be in them: its root (`Tool::root`) and its own
//!    files (its binary). Four tools of one label, as four kernels
//!    would have them: `a` executes; `b`, the same, waits for it and hits;
//!    `c` has another `/etc/conf.txt` in its root and `d` another binary
//!    (which writes "v2 " first): both miss. Labelled records are kept
//!    across tests, so whether a run executed or hit depends on earlier
//!    ones: the output is each run's result, which a record of another's
//!    would get wrong.

#![no_std]
#![no_main]

extern crate alloc;

use purebin_graph::ExitCode;
use purebin_machine::{Kernel, Process, println};
use purebin_posix::fs::{Files, Tree, Var};
use purebin_run::{Run, Tool};
use purebin_timeline::Timeline;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let net = purebin_net::Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs();
    println!("== two tools, then their input edited");
    let hits = hits(k);
    let (argv, argv_report) = argv(k);
    let (labelled, labelled_report) = labelled(k);
    // Each part's report once it's done, before the next starts.
    k.exit_code(purebin_machine::exit_code::phases(
        &[
            purebin_run::evaluate(hits),
            purebin_run::evaluate(argv),
            purebin_run::evaluate(labelled),
        ],
        move |part, _| match part {
            0 => println!("== runs that differ only in their arguments"),
            1 => {
                argv_report();
                println!("== a labelled tool's key");
            }
            _ => labelled_report(),
        },
    ));
}

/// Part 1: `a` and `b`, the same run of two tools with the same binary
/// (`copy`), and `c`, a run mounting `b`'s output, over two versions of
/// `/src`.
fn hits(k: &mut Kernel) -> &'static dyn ExitCode {
    // Two versions of /src: the first, then /in.txt edited.
    let v0 = Tree::empty().file("/in.txt", b"one\n");
    let src = Timeline::new(&[
        ("the first", v0.clone()),
        ("/src/in.txt edited", v0.file("/in.txt", b"two\n")),
    ]);
    // a and b each execute: another tool's records aren't theirs, even
    // with the same binary, arguments and inputs (its setup could differ).
    let a = copy(k).run(&[], &[src.into()]);
    let b = copy(k).run(&[], &[src.into()]);
    // c, a run of its own, executes once b has its output (it mounts it).
    let c = show(k).run(&[], &[src.into(), b.output().into()]);
    // a's, b's and c's statuses, observed for each version of /src. For
    // the second, a and b decide again (the code is unknown until they
    // have), and c executes again with b's new output.
    let ran = purebin_run::graph::first_failure(&[a, b, c]);
    purebin_timeline::steps(ran, src.len(), move |step, _| match src.next(step) {
        Some(label) => println!("-- {label}"),
        None => println!(
            "a: ran {}x, {} cache hits; b: ran {}x, {} cache hits",
            a.executions(),
            a.hits(),
            b.executions(),
            b.hits()
        ),
    })
}

/// The tool `show` (`user/show.c`: shows what `/b/copy.txt` says), with
/// `/src` and `/b` its inputs.
fn show(k: &mut Kernel) -> &'static Tool {
    Tool::new(k, "/bin/show", &["/src", "/b"], c_syscalls).files(
        "/bin",
        Tree::empty().file("/show", purebin_machine::include_aligned!("../bin/show")),
    )
}

/// The tool "copy": `/src/in.txt` to `/copy.txt`, after a 50 ms sleep
/// (`bin/copy`, from `user/copy.c`): the scheduler takes steps while an
/// execution of it is in flight. Its root is a scratch tree.
fn copy(k: &mut Kernel) -> &'static Tool {
    Tool::new(k, "/bin/copy", &["/src"], c_syscalls).files(
        "/bin",
        Tree::empty().file("/copy", purebin_machine::include_aligned!("../bin/copy")),
    )
}

/// Part 2: runs of the tool "echo" (`user/echo.c`: its argument into
/// `/said.txt`; no inputs, its root a scratch tree) with argv `one`
/// and `two`; their report.
fn argv(k: &mut Kernel) -> (&'static dyn ExitCode, impl Fn() + 'static) {
    let echo = Tool::new(k, "/bin/echo", &[], c_syscalls).files(
        "/bin",
        Tree::empty().file("/echo", purebin_machine::include_aligned!("../bin/echo")),
    );
    let a = echo.run(&["one"], &[]);
    let b = echo.run(&["two"], &[]);
    // Both runs' statuses; b's output.
    let ran = purebin_run::graph::first_failure(&[a, b]);
    (ran, move || {
        let said = b.output().tree().read("/said.txt");
        let said = said.as_deref().unwrap_or(b"(nothing)\n");
        println!(
            "b said: {}",
            core::str::from_utf8(said).unwrap_or("?").trim_end()
        );
        println!(
            "a: ran {}x, {} cache hits; b: ran {}x, {} cache hits",
            a.executions(),
            a.hits(),
            b.executions(),
            b.hits()
        );
    })
}

/// Part 3: four labelled tools "conf"; their report.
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
    let all = purebin_run::graph::first_failure(&[a, b, c, d]);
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
                .map(|b| {
                    alloc::string::String::from_utf8_lossy(&b[..])
                        .trim_end()
                        .into()
                })
                .unwrap_or(alloc::string::String::from("-"));
            println!("{name} ({what}): status {:?}, out: {out}", run.status());
        }
    })
}

/// The tool "conf" (`elf`: copies `/etc/conf.txt` to `/conf.txt`)
/// with `conf` in its root (`Tool::root`), labelled "conf 2"; its run.
fn conf(k: &mut Kernel, elf: &'static [u8], conf: &'static [u8]) -> &'static Run {
    let tool =
        Tool::new(k, "/bin/conf", &[], c_syscalls).files("/bin", Tree::empty().file("/conf", elf));
    tool.root(Tree::empty().file("/etc/conf.txt", conf))
        .identity("conf 3");
    tool.run(&[], &[])
}

/// What the C programs here (musl, stdio) call, of process `p`.
fn c_syscalls(p: &'static Process, fds: &'static purebin_posix::fd::Fds, files: &'static Files) {
    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_posix::fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        CLOCK_NANOSLEEP => purebin_posix::thread::clock_nanosleep,
        NANOSLEEP       => purebin_posix::thread::nanosleep,
        OPENAT          => files.openat(),
    });
}
