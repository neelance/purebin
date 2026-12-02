//! Kernel for the action cache's keys and hits: three parts, one after
//! another (`purebin_machine::exit_code::phases`), each with its own tools. See
//! NOTES.md.
//!
//! 1. A run that was never executed: `b` is a run of the tool "copy" with
//!    the same arguments and inputs as `a` (a second tool of that name:
//!    runs of one tool with the same arguments and inputs would be one
//!    run), so its first decision waits for `a`'s execution in flight and
//!    is then a cache hit. Another program (`c`) starting a run must not
//!    touch `b`'s read sets, or an edit of their input wouldn't reach `b`.
//! 2. Runs of a tool that differ only in their arguments: runs of the tool
//!    "echo" with argv `one` and `two` and nothing else to read.
//!    Arguments are part of what a run does, so the second must execute,
//!    not be the first one's cache hit.
//! 3. A labelled tool's key: records of a tool keyed by a label
//!    (`Tool::identity`) stand for any kernel, so what the kernel image
//!    held for it must be in them: its root (`Tool::root`) and its
//!    embedded binary. Four tools of one name and label, as four kernels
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
use purebin_timeline::Timeline;
use purebin_posix::fs::{Files, Tree, Var};
use purebin_posix::run::{Run, Tool};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    cache.use_for_runs();
    println!("== a run in flight, then its input edited");
    let hits = hits(k);
    let (argv, argv_report) = argv(k);
    let (labelled, labelled_report) = labelled(k);
    // Each part's report once it's done, before the next starts.
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(hits), purebin_posix::evaluate(argv), purebin_posix::evaluate(labelled)], move |part, _| match part {
        0 => println!("== runs that differ only in their arguments"),
        1 => {
            argv_report();
            println!("== a labelled tool's key");
        }
        _ => labelled_report(),
    }));
}

/// Part 1: `a` and `b`, the same run of two tools named "copy", and `c`,
/// a run mounting `b`'s output, over two versions of `/src`.
fn hits(k: &mut Kernel) -> &'static dyn ExitCode {
    // Two versions of /src: the first, then /in.txt edited.
    let v0 = Tree::empty().file("/in.txt", b"one\n");
    let src = Timeline::new(&[("the first", v0.clone()), ("/src/in.txt edited", v0.file("/in.txt", b"two\n"))]);
    // a executes (a miss) and stores; b, the same run of another tool of
    // that name, waits for a's execution in flight: a hit.
    let a = copy(k).run(&["copy"], &[src.into()]);
    let b = copy(k).run(&["copy"], &[src.into()]);
    // c, a run of its own, executes once b has its output (it mounts it).
    let c = show(k).run(&["show"], &[src.into(), b.output().at("/out").into()]);
    // a's, b's and c's statuses, observed for each version of /src. For
    // the second, a and b decide again (the code is unknown until they
    // have), and c executes again with b's new output.
    let ran = purebin_posix::graph::first_failure(&[a, b, c]);
    purebin_timeline::steps(ran, src.len(), move |step, _| match src.next(step) {
        Some(label) => println!("-- {label}"),
        None => println!("a: ran {}x, {} cache hits; b: ran {}x, {} cache hits", a.executions(), a.hits(), b.executions(), b.hits()),
    })
}

/// The tool `c` (`user/show.c`: shows what `/b/copy.txt` says), with
/// `/src` and `/b` its inputs.
fn show(k: &mut Kernel) -> &'static Tool {
    Tool::new(k, "c", purebin_machine::include_aligned!("../bin/show"), &["/src", "/b"], c_syscalls)
}

/// The tool "copy": `/src/in.txt` to `/out/copy.txt`, after a 50 ms sleep
/// (`bin/copy`, from `user/copy.c`): the scheduler takes steps while an
/// execution of it is in flight. Its root is a scratch tree.
fn copy(k: &mut Kernel) -> &'static Tool {
    Tool::new(k, "copy", purebin_machine::include_aligned!("../bin/copy"), &["/src"], c_syscalls)
}

/// Part 2: runs of the tool "echo" (`user/echo.c`: its argument into
/// `/out/said.txt`; no inputs, its root a scratch tree) with argv `one`
/// and `two`; their report.
fn argv(k: &mut Kernel) -> (&'static dyn ExitCode, impl Fn() + 'static) {
    let echo = Tool::new(k, "echo", purebin_machine::include_aligned!("../bin/echo"), &[], c_syscalls);
    let a = echo.run(&["echo", "one"], &[]);
    let b = echo.run(&["echo", "two"], &[]);
    // Both runs' statuses; b's output.
    let ran = purebin_posix::graph::first_failure(&[a, b]);
    (ran, move || {
        let said = b.output().tree().read("/out/said.txt");
        let said = said.as_deref().unwrap_or(b"(nothing)\n");
        println!("b said: {}", core::str::from_utf8(said).unwrap_or("?").trim_end());
        println!("a: ran {}x, {} cache hits; b: ran {}x, {} cache hits", a.executions(), a.hits(), b.executions(), b.hits());
    })
}

/// Part 3: four labelled tools "conf"; their report.
fn labelled(k: &mut Kernel) -> (&'static dyn ExitCode, impl Fn() + 'static) {
    let elf = purebin_machine::include_aligned!("../bin/conf");
    let a = conf(k, elf, b"one\n");
    let b = conf(k, elf, b"one\n");
    let c = conf(k, elf, b"two\n");
    let d = conf(k, purebin_machine::include_aligned!("../bin/conf2"), b"one\n");
    let all = purebin_posix::graph::first_failure(&[a, b, c, d]);
    (all, move || {
        for (name, run, what) in [("a", a, "the first"), ("b", b, "the same"), ("c", c, "another /etc/conf.txt"), ("d", d, "another binary")] {
            let out = run.output().tree().read("/out/conf.txt").map(|b| alloc::string::String::from_utf8_lossy(&b[..]).trim_end().into()).unwrap_or(alloc::string::String::from("-"));
            println!("{name} ({what}): status {:?}, out: {out}", run.status());
        }
    })
}

/// The tool "conf" (`elf`: copies `/etc/conf.txt` to `/out/conf.txt`)
/// with `conf` in its root (`Tool::root`), labelled "conf 2"; its run.
fn conf(k: &mut Kernel, elf: &'static [u8], conf: &'static [u8]) -> &'static Run {
    let tool = Tool::new(k, "conf", elf, &[], c_syscalls);
    tool.root(Tree::empty().file("/etc/conf.txt", conf)).identity("conf 2");
    tool.run(&["conf"], &[])
}

/// What the C programs here (musl, stdio) call, of process `p`.
fn c_syscalls(p: &'static Process, fds: &'static purebin_posix::fd::Fds, files: &'static Files) {
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS   => purebin_posix::process::set_tid_address,
        SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
        CLOCK_NANOSLEEP   => purebin_posix::thread::clock_nanosleep,
        NANOSLEEP         => purebin_posix::thread::nanosleep,
        IOCTL             => purebin_posix::console::ioctl_not_a_tty,
        BRK               => purebin_posix::mem::brk,
        MMAP              => purebin_posix::mem::mmap,
        MUNMAP            => purebin_posix::mem::munmap,
        OPENAT            => files.openat(),
        READ              => fds.read(),
        READV             => fds.readv(),
        WRITE             => fds.write(),
        WRITEV            => fds.writev(),
        LSEEK             => fds.lseek(),
        CLOSE             => fds.close(),
        EXIT_GROUP        => purebin_posix::process::exit,
    });
}
