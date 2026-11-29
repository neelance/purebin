//! Kernel for a map whose runs are a chain per item: `gen` turns each
//! `.def` into a `.h` (codegen's tool), then a Lua step (`size.lua`) reads
//! that `.h` from gen's output and writes `<name>.size`; only the sizes
//! are merged into the result. The input is a timeline of edits; which
//! runs go again is the test. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, println};
use purebin_map::{Map, Tool, files};
use purebin_posix as sys;
use purebin_timeline::Timeline;
use sys::fs::{Source, Tree, Var};

purebin::entry!(setup);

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
        ("make b.def fail (its gen fails: its size isn't run)", v4),
        ("put back b.def (both from the cache)", v5),
    ]);
    let cache = purebin_host::cache::open(purebin_host::host_cache!());

    let generate = Tool::new(k, cache, "gen", purebin::include_aligned!("../bin/gen"), &["/"], |p, fds, files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            OPENAT          => files.openat(),
            READ            => fds.read(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            CLOSE           => fds.close(),
            MKDIRAT         => files.mkdirat(),
            IOCTL           => sys::console::ioctl_not_a_tty,
            EXIT_GROUP      => sys::process::exit,
        });
    });
    let size = Tool::new(k, cache, "size", purebin::include_aligned!("../bin/lua"), &["/", "/tool"], |p, fds, files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS   => sys::process::set_tid_address,
            SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
            CLOCK_GETTIME     => sys::time::clock_gettime,
            MMAP              => sys::mem::mmap,
            MREMAP            => sys::mem::mremap_copy,
            MUNMAP            => sys::mem::munmap,
            OPENAT            => files.openat(),
            READ              => fds.read(),
            READV             => fds.readv(),
            WRITE             => fds.write(),
            WRITEV            => fds.writev(),
            LSEEK             => fds.lseek(),
            CLOSE             => fds.close(),
            RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
            RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,
            IOCTL             => sys::console::ioctl_not_a_tty,
            EXIT_GROUP        => sys::process::exit,
        });
    });
    let script = Source::new();
    script.file("/size.lua", include_bytes!("../files/size.lua"));
    let input_var: &'static dyn Var = input;
    let script_var: &'static dyn Var = script;

    // Per .def: gen on the input, then size on gen's output; only the
    // sizes are merged.
    let step = Map::build("chain", input, move |tree, g| {
        for path in files(tree).iter().filter(|p| p.ends_with(".def")) {
            let a = g.run(generate, &["gen", path], &[input_var.into()]);
            let h = alloc::format!("{}.h", path.trim_end_matches(".def"));
            let b = g.run(size, &["lua", "/tool/size.lua", &h], &[a.into(), script_var.into()]);
            g.merge(b);
        }
    });

    k.exit_code(purebin_timeline::steps(step, input.len(), move |n, status| {
        println!("   [gen ran {}x, size ran {}x, published {}x, exit {status}]", generate.runs(), size.runs(), step.publishes());
        let out = step.reader().tree();
        for (path, item) in out.walk() {
            if let sys::fs::Item::File { bytes, .. } = item
                && path.ends_with(".size")
            {
                println!("   {path}: {}", core::str::from_utf8(&bytes).unwrap_or("?").trim_end());
            }
        }
        if let Some(label) = input.next(n) {
            println!("-- {label}");
        }
    }));
}
