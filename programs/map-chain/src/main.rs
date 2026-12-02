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
use purebin_posix::run::Tool;
use purebin_timeline::Timeline;
use purebin_posix::fs::Tree;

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
        ("edit README (no run read it; it's in the output)", v2),
        ("uppercase a.def (gen runs again, writes the same a.h: its size doesn't)", v3),
        ("make b.def fail (its gen fails: its size waits)", v4),
        ("put back b.def (gen from the cache; size's result stands)", v5),
    ]);
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    cache.use_for_runs(); // every run answered from the cache when it can be

    let generate = Tool::new(k, "gen", purebin_machine::include_aligned!("../bin/gen"), &["/"], |p, fds, files| {
        purebin_machine::syscalls!(p, {
            SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
            OPENAT          => files.openat(),
            READ            => fds.read(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            CLOSE           => fds.close(),
            MKDIRAT         => files.mkdirat(),
            IOCTL           => purebin_posix::console::ioctl_not_a_tty,
            EXIT_GROUP      => purebin_posix::process::exit,
        });
    });
    // "size" (`user/size.c`): gen's output at `/`.
    let size = Tool::new(k, "size", purebin_machine::include_aligned!("../bin/size"), &["/"], c_syscalls);

    // Per .def: gen on the input, then size on gen's output; only the
    // sizes are merged.
    let step = Map::new("chain", input, move |tree, g| {
        for path in files(tree).iter().filter(|p| p.ends_with(".def")) {
            let a = g.run(generate, &["gen", path], &[input.into()]);
            let h = alloc::format!("{}.h", path.trim_end_matches(".def"));
            let b = g.run(size, &["size", &h], &[a.output().at("/out").into()]);
            g.merge(b);
        }
    });

    k.exit_code(purebin_posix::evaluate(purebin_timeline::steps(step, input.len(), move |n, status| {
        println!("   [gen ran {}x, size ran {}x, published {}x, exit {status}]", generate.runs(), size.runs(), step.publishes());
        let out = step.reader().tree();
        for (path, item) in out.walk() {
            if let purebin_posix::fs::Item::File { bytes, .. } = item
                && path.ends_with(".size")
            {
                println!("   {path}: {}", core::str::from_utf8(&bytes).unwrap_or("?").trim_end());
            }
        }
        if let Some(label) = input.next(n) {
            println!("-- {label}");
        }
    })));
}

/// What the C program here (musl, stdio) calls, of process `p`.
fn c_syscalls(p: &purebin_machine::Process, fds: &'static purebin_posix::fd::Fds, files: &'static purebin_posix::fs::Files) {
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
        SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
        IOCTL           => purebin_posix::console::ioctl_not_a_tty,
        OPENAT          => files.openat(),
        READV           => fds.readv(),
        WRITEV          => fds.writev(),
        CLOSE           => fds.close(),
        MMAP            => purebin_posix::mem::mmap,
        MUNMAP          => purebin_posix::mem::munmap,
        EXIT_GROUP      => purebin_posix::process::exit,
    });
}
