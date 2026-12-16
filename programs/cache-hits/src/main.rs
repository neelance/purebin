//! Kernel for the action cache's keys and hits: five parts, one after
//! another (setup's `async` block), each with its own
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
//!    kernel image held for it: its root (a tree mounted at `/`) and its
//!    binary (mounted read-only at `/bin`). Four tools of one label, as
//!    four kernels would have them: `a` executes; `b`, the same, waits
//!    for it and hits; `c` has another `/etc/conf.txt` in its root and `d`
//!    another binary (which writes "v2 " first), and both miss. Labelled records are kept across
//!    tests, so whether a run executed or hit depends on earlier ones. The
//!    output is each run's result, which a record of another's would get
//!    wrong.
//! 4. A label for a tool's mounts (`Tool::mounts_identity`): `e` and `f`
//!    have the same label for their `/bin` but other binaries (`conf2`,
//!    then `conf`), so `f`, decided after `e`, gets `e`'s record: the
//!    label, not the binary, is in the key. Their records are shared
//!    across architectures.
//! 5. A run that depends on a value (`Tool::depends_on`), `one`, then
//!    `two`, then `one` again. The program sees nothing of it, but the
//!    value is in the key: the run executes for each, and for the last it
//!    gets the first one's record.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use core::cell::Cell;
use core::future::Future;
use core::str;

use purebin_graph::Node;
use purebin_machine::{Failure, Kernel, Process, println};
use purebin_net::Net;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Source, Tree};
use purebin_posix::{fd, mem, process, thread};
use purebin_run::{Run, Tool, Value, first_failure, shown, wait};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs();
    println!("== two tools, then their input edited");
    let hits = hits(k);
    let argv = argv(k);
    let labelled = labelled(k);
    let k_mounts = mounts_tools(k);
    let value = value(k);
    // Each part's report once it's done, before the next starts.
    async move {
        hits.await?;
        println!("== runs that differ only in their arguments");
        argv.await?;
        println!("== a labelled tool's key");
        labelled.await?;
        println!("== a label for a tool's mounts");
        let (e, f) = mounts_labelled(k_mounts);
        wait(e).await?;
        wait(f).await?;
        for (name, run, what) in [("e", e, "conf2"), ("f", f, "conf, the same label")] {
            let out = conf_out(run).await;
            println!("{name} ({what}): status {}, out: {out}", shown(run.status()));
        }
        println!("== a value a run depends on");
        value.await
    }
}

/// Part 1: `a` and `b`, the same run of two tools with the same binary
/// (`copy`), and `c`, a run mounting `b`'s output, over two versions of
/// `/src`.
fn hits(k: &mut Kernel) -> impl Future<Output = Result<(), Failure>> + use<> {
    let v0 = Tree::empty().file("/in.txt", b"one\n");
    let src = Source::new();
    src.set(v0.clone());
    // a and b each execute: another tool's records aren't theirs, even
    // with the same binary, arguments and inputs.
    let a = copy(k).mount("/src", src).run(&[]);
    let b = copy(k).mount("/src", src).run(&[]);
    // c mounts b's output, so it executes once b has it.
    let c = show(k).mount("/src", src).mount("/b", b.output()).run(&[]);
    // a's, b's and c's statuses, observed for each version of /src. For
    // the second, a and b decide again (the code is unknown until they
    // have), and c executes again with b's new output.
    let ran = [a, b, c];
    async move {
        first_failure(&ran).await?;
        src.set(v0.file("/in.txt", b"two\n"));
        println!("-- /src/in.txt edited");
        first_failure(&ran).await?;
        println!(
            "a: ran {}x, {} cache hits; b: ran {}x, {} cache hits",
            a.executions(),
            a.hits(),
            b.executions(),
            b.hits()
        );
        Ok(())
    }
}

/// The tool `show` (`user/show.rs`), which shows what `/b/copy.txt` says.
fn show(k: &mut Kernel) -> &'static Tool {
    Tool::new(k, "/bin/show", c_syscalls).mount_read_only(
        "/bin",
        Tree::empty().file("/show", purebin_machine::include_aligned!("../bin/show")),
    )
}

/// The tool "copy" (`user/copy.rs`) copies `/src/in.txt` to `/copy.txt`
/// after a 50 ms sleep, so the scheduler takes steps while an execution
/// of it is in flight.
fn copy(k: &mut Kernel) -> &'static Tool {
    Tool::new(k, "/bin/copy", c_syscalls).mount_read_only(
        "/bin",
        Tree::empty().file("/copy", purebin_machine::include_aligned!("../bin/copy")),
    )
}

/// Part 2: runs of the tool "echo" (`user/echo.rs`, which writes its
/// argument into `/said.txt`) with argv `one` and `two`, and their report.
fn argv(k: &mut Kernel) -> impl Future<Output = Result<(), Failure>> + use<> {
    let echo = Tool::new(k, "/bin/echo", c_syscalls).mount_read_only(
        "/bin",
        Tree::empty().file("/echo", purebin_machine::include_aligned!("../bin/echo")),
    );
    let a = echo.run(&["one"]);
    let b = echo.run(&["two"]);
    let runs = [a, b];
    async move {
        first_failure(&runs).await?;
        let said = purebin_run::tree(b.output()).await?.read("/said.txt");
        let said = said.as_deref().unwrap_or(b"(nothing)\n");
        println!("b said: {}", str::from_utf8(said).unwrap_or("?").trim_end());
        println!(
            "a: ran {}x, {} cache hits; b: ran {}x, {} cache hits",
            a.executions(),
            a.hits(),
            b.executions(),
            b.hits()
        );
        Ok(())
    }
}

/// Part 3: four labelled tools "conf", and their report.
fn labelled(k: &mut Kernel) -> impl Future<Output = Result<(), Failure>> + use<> {
    let elf = purebin_machine::include_aligned!("../bin/conf");
    let a = conf(k, elf, b"one\n");
    let b = conf(k, elf, b"one\n");
    let c = conf(k, elf, b"two\n");
    let d = conf(
        k,
        purebin_machine::include_aligned!("../bin/conf2"),
        b"one\n",
    );
    let runs = [a, b, c, d];
    async move {
        first_failure(&runs).await?;
        for (name, run, what) in [
            ("a", a, "the first"),
            ("b", b, "the same"),
            ("c", c, "another /etc/conf.txt"),
            ("d", d, "another binary"),
        ] {
            let out = conf_out(run).await;
            println!("{name} ({what}): status {}, out: {out}", shown(run.status()));
        }
        Ok(())
    }
}

/// What `run` of "conf" wrote, else `-`.
async fn conf_out(run: &'static Run) -> String {
    let out = purebin_run::tree(run.output()).await;
    out.ok()
        .and_then(|t| t.read("/conf.txt"))
        .map(|b| String::from_utf8_lossy(&b[..]).trim_end().into())
        .unwrap_or(String::from("-"))
}

/// Part 4's two tools: "conf" with `conf2`, then with `conf`, each with
/// the binary under the mounts label "conf binary 1".
fn mounts_tools(k: &mut Kernel) -> [&'static Tool; 2] {
    [
        mounts_tool(k, purebin_machine::include_aligned!("../bin/conf2")),
        mounts_tool(k, purebin_machine::include_aligned!("../bin/conf")),
    ]
}

fn mounts_tool(k: &mut Kernel, elf: &'static [u8]) -> &'static Tool {
    Tool::new(k, "/bin/conf", c_syscalls)
        .mount_read_only("/bin", Tree::empty().file("/conf", elf))
        .mounts_identity("conf binary 1")
        .mount("/", Tree::empty().file("/etc/conf.txt", b"one\n"))
        .identity("conf 3")
}

/// Part 4's runs, `e` and `f`: `f` is decided once `e` has its result.
fn mounts_labelled([e, f]: [&'static Tool; 2]) -> (&'static Run, &'static Run) {
    (e.run(&[]), f.run(&[]))
}

/// A run of the tool "conf", labelled "conf 3": `elf` copies
/// `/etc/conf.txt`, which is `conf` in its root, to `/conf.txt`.
fn conf(k: &mut Kernel, elf: &'static [u8], conf: &'static [u8]) -> &'static Run {
    Tool::new(k, "/bin/conf", c_syscalls)
        .mount("/", Tree::empty().file("/etc/conf.txt", conf))
        .mount_read_only("/bin", Tree::empty().file("/conf", elf))
        .identity("conf 3")
        .run(&[])
}

/// Part 5's value.
struct Setting(Cell<&'static str>);

impl Node for Setting {
    fn ready(&self) -> bool {
        true
    }
}

impl Value for Setting {
    fn value(&self) -> Option<String> {
        Some(String::from(self.0.get()))
    }
}

/// Part 5: a run of "echo" for three values of a setting.
fn value(k: &mut Kernel) -> impl Future<Output = Result<(), Failure>> + use<> {
    let setting: &'static Setting = Box::leak(Box::new(Setting(Cell::new("one"))));
    let run = Tool::new(k, "/bin/echo", c_syscalls)
        .mount_read_only(
            "/bin",
            Tree::empty().file("/echo", purebin_machine::include_aligned!("../bin/echo")),
        )
        .depends_on(setting)
        .run(&["three"]);
    async move {
        for value in ["one", "two", "one"] {
            setting.0.set(value);
            purebin_machine::subsystem::changed();
            wait(run).await?;
            println!("{value}: ran {}x, {} cache hits", run.executions(), run.hits());
        }
        Ok(())
    }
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
