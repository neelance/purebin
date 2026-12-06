//! Kernel for a map whose runs are a chain per item: `gen` turns each
//! `.def` into a `.h` (codegen's tool), then a C step (`size`) reads
//! that `.h` from gen's output and writes `<name>.size`; only the sizes
//! are merged into the result. The input is a timeline of edits; which
//! runs go again is the test. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin_machine::{Kernel, println};
use purebin_map::{Map, files};
use purebin_posix::fs::Tree;
use purebin_run::Tool;
use purebin_timeline::Timeline;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let v0 = Tree::empty()
        .file("/a.def", b"struct alpha\nfield one\n")
        .file("/b.def", b"struct beta\nfield two\n")
        .file("/README", b"Not read by any run.\n");
    let v1 = v0.file("/b.def", b"struct beta\nfield two\nfield three\n");
    let v2 = v1.file("/README", b"Still not read.\n");
    let v3 = v2.file("/a.def", b"STRUCT ALPHA\nFIELD ONE\n");
    let v4 = v3.file("/b.def", b"struct beta\nfail\n");
    let v5 = v4.file("/b.def", b"struct beta\nfield two\nfield three\n");
    let input = Timeline::new(&[
        ("the input", v0),
        ("edit b.def (its gen and its size run again)", v1),
        ("edit README (no run read it)", v2),
        (
            "uppercase a.def (gen runs again, writes the same a.h: its size doesn't)",
            v3,
        ),
        ("make b.def fail (its gen fails: its size waits)", v4),
        (
            "put back b.def (gen from the cache; size's result stands)",
            v5,
        ),
    ]);
    let net = purebin_net::Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs(); // every run answered from the cache when it can be

    let generate = Tool::new(k, "/bin/gen", &["/"], |p, fds, files| {
        purebin_posix::process::startup(p);
        purebin_posix::fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT  => files.openat(),
            MKDIRAT => files.mkdirat(),
        });
    })
    .files(
        "/bin",
        Tree::empty().file("/gen", purebin_machine::include_aligned!("../bin/gen")),
    );
    // "size" (`user/size.c`): gen's output at `/`.
    let size = Tool::new(k, "/bin/size", &["/"], c_syscalls).files(
        "/bin",
        Tree::empty().file("/size", purebin_machine::include_aligned!("../bin/size")),
    );

    // Per .def: gen on the input, then size on gen's output; only the
    // sizes are merged.
    let step = Map::new("chain", input, move |tree, g| {
        for path in files(tree).iter().filter(|p| p.ends_with(".def")) {
            let a = g.run(generate, &[path], &[input.into()]);
            let h = alloc::format!("{}.h", path.trim_end_matches(".def"));
            let b = g.run(size, &[&h], &[a.output().into()]);
            g.merge(b);
        }
    });

    k.exit_code(purebin_run::evaluate(purebin_timeline::steps(
        step,
        input.len(),
        move |n, status| {
            println!(
                "   [gen ran {}x, size ran {}x, published {}x, exit {status}]",
                generate.runs(),
                size.runs(),
                step.publishes()
            );
            let out = step.reader().tree();
            for (path, item) in out.walk() {
                if let purebin_posix::fs::Item::File { bytes, .. } = item
                    && path.ends_with(".size")
                {
                    println!(
                        "   {path}: {}",
                        core::str::from_utf8(&bytes).unwrap_or("?").trim_end()
                    );
                }
            }
            if let Some(label) = input.next(n) {
                println!("-- {label}");
            }
        },
    )));
}

/// What the C program here (musl, stdio) calls, of process `p`.
fn c_syscalls(
    p: &purebin_machine::Process,
    fds: &'static purebin_posix::fd::Fds,
    files: &'static purebin_posix::fs::Files,
) {
    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_posix::fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT => files.openat(),
    });
}
