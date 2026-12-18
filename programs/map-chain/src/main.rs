//! Kernel for a map whose runs are a chain per item: `gen` (codegen's
//! tool) turns each `.def` into a `.h`, then a second step (`size`) reads that
//! `.h` from gen's output and writes `<name>.size`. Only the sizes are
//! the map's layers. The input is a source set to one edit after another; which runs go
//! again is the test. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use core::str;

use purebin_machine::{Failure, Kernel, Process, println};
use purebin_map::Map;
use purebin_net::Net;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Item, Source, Tree};
use purebin_posix::{fd, mem, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let v0 = Tree::empty()
        .file("/a.def", b"struct alpha\nfield one\n")
        .file("/b.def", b"struct beta\nfield two\n")
        .file("/README", b"Not read by any run.\n");
    let v1 = v0.file("/b.def", b"struct beta\nfield two\nfield three\n");
    let v2 = v1.file("/README", b"Still not read.\n");
    let v3 = v2.file("/a.def", b"STRUCT ALPHA\nFIELD ONE\n");
    let v4 = v3
        .file("/b.def", b"struct beta\nfail\n")
        .file("/a.def", b"struct alpha\nfield four\n");
    let v5 = v4.file("/b.def", b"struct beta\nfield two\nfield three\n");
    let v6 = v5.remove("/b.def");
    let v7 = v5.clone();
    let input = Source::new();
    input.set(v0);
    let edits = [
        ("edit b.def (its gen and its size run again)", v1),
        ("edit README (no run read it)", v2),
        (
            "uppercase a.def (gen runs again, writes the same a.h: its size doesn't)",
            v3,
        ),
        (
            "make b.def fail, edit a.def (b's gen fails, its size is behind it; a's chain runs)",
            v4,
        ),
        (
            "put back b.def (gen from the cache; size's result stands)",
            v5,
        ),
        (
            "remove b.def (its chain isn't a layer: both runs let go of their results)",
            v6,
        ),
        (
            "put back b.def unchanged (both decide again: cache hits)",
            v7,
        ),
    ];
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs(); // every run answered from the cache when it can be

    let generate = Tool::new(k, "/bin/gen", |p, fds, files| {
        process::startup(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT  => files.openat(),
            MKDIRAT => files.mkdirat(),
        });
    })
    .mount_read_only(
        "/bin",
        Tree::empty().file(
            "/gen",
            purebin_machine::include_aligned!("../../codegen/bin/gen"),
        ),
    );
    // "size" (`user/size.rs`), with gen's output at `/`.
    let size = Tool::new(k, "/bin/size", c_syscalls).mount_read_only(
        "/bin",
        Tree::empty().file("/size", purebin_machine::include_aligned!("../bin/size")),
    );

    // Per .def, gen on the input, then size on gen's output.
    let step = Map::new("chain", input, move |tree| {
        tree.files()
            .into_iter()
            .filter_map(|p| String::from_utf8(p).ok())
            .filter(|p| p.ends_with(".def"))
            .map(|path| {
                let a = generate.mount("/", input).run(&[&path]);
                let h = alloc::format!("{}.h", path.trim_end_matches(".def"));
                size.mount("/", a.output()).run(&[&h]).into()
            })
            .collect()
    });

    async move {
        let mut edits = edits.into_iter();
        loop {
            let out = purebin_run::tree(step.reader()).await;
            let status = out.as_ref().map(drop).map_err(|&e| e);
            let out = out.unwrap_or_else(|_| Tree::empty());
            println!(
                "   [gen ran {}x, {} hits; size ran {}x, {} hits; published {}x, exit {}]",
                generate.runs(),
                generate.hits(),
                size.runs(),
                size.hits(),
                step.publishes(),
                purebin_machine::exit::code(status)
            );
            for (path, item) in out.items() {
                let path = String::from_utf8_lossy(&path);
                if let Item::File { bytes } = item
                    && path.ends_with(".size")
                {
                    let text = bytes.as_deref().map_or("not here", |b| {
                        str::from_utf8(b).unwrap_or("?").trim_end()
                    });
                    println!("   {path}: {text}");
                }
            }
            let Some((label, tree)) = edits.next() else {
                return status;
            };
            input.set(tree);
            println!("-- {label}");
        }
    }
}

/// What the program here (musl, stdio) calls.
fn c_syscalls(p: &Process, fds: &'static Fds, files: &'static Files) {
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT => files.openat(),
    });
}
