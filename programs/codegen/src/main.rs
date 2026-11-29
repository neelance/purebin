//! Kernel for a mapped build step (`purebin_map`): `bin/gen`, a stand-in code
//! generator, runs once per `.def` file of an input tree; each run is
//! cached on its own; the outputs are merged into the input. A script then
//! edits the input step by step and prints what ran, came from the cache
//! and was published. See NOTES.md.

#![no_std]
#![no_main]


use purebin_posix::fs::Tree;
use purebin_timeline::Timeline;
use purebin::{Kernel, println};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    // The input's versions, one after another: each the last one with one
    // edit (labelled: what changed, and what should rerun).
    let v0 = Tree::empty()
        .file("/schema/a.def", include_bytes!("../files/schema/a.def"))
        .file("/schema/b.def", include_bytes!("../files/schema/b.def"))
        .file("/schema/c.def", include_bytes!("../files/schema/c.def"))
        .file("/common.inc", include_bytes!("../files/common.inc"))
        .file("/README", include_bytes!("../files/README"));
    let v1 = v0.file("/schema/b.def", b"struct beta\nfield one\nfield two\n");
    let v2 = v1.file("/common.inc", b"id u64\nversion u32\n");
    let v3 = v2.file("/README", b"Still not read by any run.\n");
    let v4 = v3.file("/schema/d.def", b"struct delta\n");
    let v5 = v4.file("/schema/b.def", include_bytes!("../files/schema/b.def"));
    let v6 = v5.file("/schema/a.h", b"// hand-written\n");
    let v7 = v6.remove("/schema/a.h");
    let v8 = v7.file("/schema/b.def", b"struct beta\nfail\n");
    let v9 = v8.file("/schema/b.def", b"struct beta\nfield one\nfield two\n");
    let v10 = v9.file("/schema/b.def", b"struct beta\nfail\n");
    let v11 = v10.remove("/schema/b.def");
    let input = Timeline::new(&[
        ("the input", v0),
        ("edit schema/b.def (only its run read it)", v1),
        ("edit common.inc (a.def and c.def include it)", v2),
        ("edit README (no run read it; it's in the output)", v3),
        ("add schema/d.def", v4),
        ("put back the first schema/b.def (a run with those reads is cached)", v5),
        ("add schema/a.h to the input (a.def's run writes it: a conflict)", v6),
        ("remove it again", v7),
        ("make schema/b.def fail", v8),
        ("fix schema/b.def (as edited before: cached)", v9),
        ("make it fail again (the failed run is cached too)", v10),
        ("remove schema/b.def (its run isn't asked for any more)", v11),
    ]);

    // One run of gen per .def file; what each reads (its .def, the files
    // it includes) and writes is seen from the run.
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let generate = purebin_map::Tool::new(k, cache, "codegen", purebin::include_aligned!("../bin/gen"), &["/"], |p, fds, files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            OPENAT          => files.openat(),
            READ            => fds.read(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            CLOSE           => fds.close(),
            MKDIRAT         => files.mkdirat(),
            IOCTL           => sys::console::ioctl_not_a_tty, // stderr, for an error message
            EXIT_GROUP      => sys::process::exit,
        });
    });
    let step = purebin_map::Map::new("codegen", input, move |tree, g| {
        for path in purebin_map::files(tree).iter().filter(|p| p.ends_with(".def")) {
            let run = g.run(generate, &["gen", path], &[input.into()]);
            g.merge(run);
        }
    });

    // The output: the step's status, observed for each version of the
    // input: what ran, what came from the cache, parts of the tree.
    k.exit_code(purebin_timeline::steps(step, input.len(), move |n, _| {
        println!("   [gen ran {}x, published {}x]", generate.runs(), step.publishes());
        match n {
            0 => {
                show(step);
                print_file(step, "/schema/a.h");
            }
            1 | 5 => print_file(step, "/schema/b.count"),
            2 => print_file(step, "/schema/c.h"),
            4 => show(step),
            11 => {
                show(step);
                println!("-- done");
            }
            _ => {}
        }
        if let Some(label) = input.next(n) {
            println!("-- {label}");
        }
    }));
}

/// The output tree: its files and sizes.
fn show(step: &'static purebin_map::Map) {
    let view = step.reader().tree().view();
    let out: &dyn purebin_posix::fs::FileSystem = &view;
    for path in purebin_map::files(out) {
        let size = out.lookup(&path.as_bytes()[1..]).map(|n| out.stat(n).size).unwrap_or(0);
        println!("   {path} ({size} bytes)");
    }
}

fn print_file(step: &'static purebin_map::Map, path: &str) {
    let view = step.reader().tree().view();
    let out: &dyn purebin_posix::fs::FileSystem = &view;
    let text = out.lookup(&path.as_bytes()[1..]).ok().and_then(|n| out.contents(n));
    let text = text.as_deref().unwrap_or(b"(missing)\n");
    println!("   {path}:");
    for line in core::str::from_utf8(text).unwrap_or("?").lines() {
        println!("     {line}");
    }
}
