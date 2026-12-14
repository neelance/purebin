//! Kernel for a mapped build step (`purebin_map`): `bin/gen`, a stand-in
//! code generator, runs once per `.def` file of an input tree. Each run is
//! cached on its own, and the outputs are overlaid. A script then edits the
//! input step by step and prints what ran, came from the cache and was
//! published. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use core::str;

use purebin_machine::{Failure, Kernel, println};
use purebin_map::Map;
use purebin_net::Net;
use purebin_posix::fs::{Source, Tree};
use purebin_posix::{fd, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    // The input's versions, each the last one with one edit, labelled with
    // what changed and what should rerun.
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
    let input = Source::new();
    input.set(v0);
    let edits = [
        ("edit schema/b.def (only its run read it)", v1),
        ("edit common.inc (a.def and c.def include it)", v2),
        ("edit README (no run read it)", v3),
        ("add schema/d.def", v4),
        (
            "put back the first schema/b.def (a run with those reads is cached)",
            v5,
        ),
        (
            "add schema/a.h to the input (a.def's run saw it absent: it runs again)",
            v6,
        ),
        ("remove it again (a.def's first run stands)", v7),
        ("make schema/b.def fail", v8),
        ("fix schema/b.def (as edited before: cached)", v9),
        ("make it fail again (the failed run is cached too)", v10),
        (
            "remove schema/b.def (its run isn't asked for any more)",
            v11,
        ),
    ];

    // One run of gen per .def file. What each reads (its .def, the files
    // it includes) and writes is seen from the run.
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs(); // every run answered from the cache when it can be
    let generate = Tool::new(k, "/bin/codegen", |p, fds, files| {
        process::startup(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT  => files.openat(),
            MKDIRAT => files.mkdirat(),
        });
    })
    .mount_read_only(
        "/bin",
        Tree::empty().file("/codegen", purebin_machine::include_aligned!("../bin/gen")),
    );
    let step = Map::new("codegen", input, move |tree| {
        tree.files()
            .into_iter()
            .filter_map(|p| String::from_utf8(p).ok())
            .filter(|p| p.ends_with(".def"))
            .map(|path| generate.mount("/", input).run(&[&path]).into())
            .collect()
    });

    // The step's tree, observed for each version of the input: what ran,
    // what came from the cache, parts of the tree (empty while it has
    // none).
    async move {
        let mut edits = edits.into_iter();
        let mut n = 0;
        loop {
            let out = purebin_run::tree(step.reader()).await;
            let status = u32::from(out.is_none());
            let out = out.unwrap_or_else(Tree::empty);
            println!(
                "   [gen ran {}x, published {}x]",
                generate.runs(),
                step.publishes()
            );
            match n {
                0 => {
                    show(&out);
                    print_file(&out, "/schema/a.h");
                }
                1 | 5 => print_file(&out, "/schema/b.count"),
                2 => print_file(&out, "/schema/c.h"),
                4 => show(&out),
                11 => {
                    show(&out);
                    println!("-- done");
                }
                _ => {}
            }
            let Some((label, tree)) = edits.next() else {
                return purebin_machine::exit::status(status);
            };
            input.set(tree);
            println!("-- {label}");
            n += 1;
        }
    }
}

/// The output tree: its files and sizes.
fn show(out: &Tree) {
    for path in out.files() {
        let path = String::from_utf8_lossy(&path);
        let size = out.read(&path).map_or(0, |d| d.len());
        println!("   {path} ({size} bytes)");
    }
}

fn print_file(out: &Tree, path: &str) {
    let text = out.read(path);
    let text = text.as_deref().unwrap_or(b"(missing)\n");
    println!("   {path}:");
    for line in str::from_utf8(text).unwrap_or("?").lines() {
        println!("     {line}");
    }
}
