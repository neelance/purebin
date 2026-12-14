//! Kernel for an output whose bytes the action cache lost. `make`
//! (`user/make.rs`) writes a 1.5 MiB file, a blob of its own fetched when
//! opened, and a small one. `sum` (`cache-trees`' binary) reads them over
//! `make`'s output at `/in`, with the input at `/in/src`.
//!
//! `make.txt` changes, and both execute again. Then it changes back while
//! the host loses the large file's blob (`Cache::evict`, a test hook that
//! also forgets the results this boot read or stored) and `sum.txt`
//! changes. `make`'s first result is a hit read back from the host; `sum`
//! executes, can't have the large file, and is aborted; `make` executes
//! again, then `sum`. Then `make.txt` is edited again: `make`'s second
//! result has the same output, which is a hit with the tree its last
//! execution made. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;

use purebin_machine::{Failure, Kernel, Process, hash, println};
use purebin_net::Net;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Source, Tree};
use purebin_posix::{fd, mem, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs();
    let v0 = Tree::empty()
        .file("/make.txt", b"make\n")
        .file("/sum.txt", b"sum\n");
    let v1 = v0.file("/make.txt", b"make, edited\n");
    let v2 = v0.file("/sum.txt", b"sum, edited\n");
    let v3 = v1.file("/sum.txt", b"sum, edited\n");
    let input = Source::new();
    input.set(v0);
    let edits = [
        ("/make.txt edited", v1),
        ("/make.txt back, /sum.txt edited; the host lost big.bin", v2),
        ("/make.txt edited again", v3),
    ];
    let make = Tool::new(k, "/bin/make", c_syscalls)
        .mount("/src", input)
        .mount_read_only(
            "/bin",
            Tree::empty().file("/make", purebin_machine::include_aligned!("../bin/make")),
        )
        .run(&[]);
    let sum = Tool::new(k, "/in/bin/sum", c_syscalls)
        .mount("/in", make.output().at("/out"))
        .mount("/in/src", input)
        .mount_read_only(
            "/in/bin",
            Tree::empty().file(
                "/sum",
                purebin_machine::include_aligned!("../../cache-trees/bin/sum"),
            ),
        )
        .run(&[]);
    // The large file's blob is named by its bytes' SHA-256.
    let big: Vec<u8> = (0..1536 << 10).map(|i: usize| (i % 251) as u8).collect();
    let blob = hash::hex(&hash::sha256(&big)).into_bytes();
    async move {
        let mut edits = edits.into_iter();
        let mut step = 0;
        loop {
            let status = purebin_run::wait(sum).await;
            println!(
                "make: ran {}x, {} cache hits; sum: ran {}x",
                make.executions(),
                make.hits(),
                sum.executions()
            );
            if step == 1 {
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
