//! Kernel for an output whose bytes the action cache lost. `make`
//! (`user/make.rs`) writes a 1.5 MiB file, a blob of its own fetched when
//! opened, and a small one with the first line of its input. `sum`
//! (`cache-trees`' binary) reads them at `/in`, with the input at
//! `/in/src`: one run over `make`'s output, one over a map of it, and one
//! over an overlay with it.
//!
//! `make.txt` changes twice, and changes back while the host loses the
//! large file's blob (`Cache::evict`, a test hook that also forgets the
//! results this boot read or stored) and `sum.txt` changes. `make`'s
//! result is then a hit read back from the host; a `sum` executes, can't
//! have the large file, and is aborted; `make` executes again, then each
//! `sum`. Then `make.txt` is as at the start: `make`'s first result has
//! the same output, which is a hit with the tree its last execution made.
//! See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;

use purebin_machine::{Failure, Kernel, Process, hash, println};
use purebin_map::Map;
use purebin_net::Net;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Source, Tree, Var};
use purebin_posix::{fd, fs, mem, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs();
    let v = |make, sum| Tree::empty().file("/make.txt", make).file("/sum.txt", sum);
    let input = Source::new();
    input.set(v(b"make\nmore\n", b"sum\n"));
    let edits = [
        ("/make.txt's second line gone", v(b"make\n", b"sum\n")),
        ("/make.txt edited", v(b"edited\n", b"sum\n")),
        (
            "/make.txt back, /sum.txt edited; the host lost big.bin",
            v(b"make\n", b"sum, edited\n"),
        ),
        ("/make.txt's second line back", v(b"make\nmore\n", b"sum, edited\n")),
    ];
    let make = Tool::new(k, "/bin/make", c_syscalls)
        .mount("/src", input)
        .mount_read_only(
            "/bin",
            Tree::empty().file("/make", purebin_machine::include_aligned!("../bin/make")),
        )
        .run(&["a line"]);
    // The output as it is, as a map's only layer, and over another tree.
    let out = make.output().at("/out");
    let map = Map::new("map", input, move |_| alloc::vec![out.into()]);
    let below = Tree::empty().file("/small.txt", b"hidden\n").var();
    let sums = [
        ("OF=output", out as &'static dyn Var),
        ("OF=map", map.reader()),
        ("OF=overlay", fs::overlay(&[below, out])),
    ]
    .map(|(name, of)| {
        let sum = Tool::new(k, "/in/bin/sum", c_syscalls)
            .mount("/in", of)
            .mount("/in/src", input)
            .mount_read_only(
                "/in/bin",
                Tree::empty().file(
                    "/sum",
                    purebin_machine::include_aligned!("../../cache-trees/bin/sum"),
                ),
            )
            .env(Vec::leak(alloc::vec![name])) // a key of its own
            .run(&[]);
        (name, sum)
    });
    // The large file's blob is named by its bytes' SHA-256.
    let big: Vec<u8> = (0..1536 << 10).map(|i: usize| (i % 251) as u8).collect();
    let blob = hash::hex(&hash::sha256(&big)).into_bytes();
    async move {
        let mut edits = edits.into_iter();
        let mut step = 0;
        loop {
            let status = purebin_run::first_failure(&sums.map(|(_, sum)| sum)).await;
            println!("make: ran {}x, {} cache hits", make.executions(), make.hits());
            for (name, sum) in sums {
                println!("{name}: ran {}x", sum.executions());
            }
            if step == 2 {
                cache.evict(&blob);
            }
            let Some((label, tree)) = edits.next() else {
                return status;
            };
            input.set(tree);
            println!("-- {label}");
            step += 1;
        }
    }
}

/// What `make` and `sum` (musl, stdio) call.
fn c_syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT     => files.openat(),
        MKDIRAT    => files.mkdirat(),
        NEWFSTATAT => files.newfstatat(),
        FSTAT      => fds.fstat(),
        FCNTL      => fds.fcntl(),
        GETDENTS64 => fds.getdents64(),
    });
}
