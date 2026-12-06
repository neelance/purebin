//! Kernel for an output whose bytes the action cache lost: `make`
//! (`user/make.c`) writes a 1.5 MiB file (fetched when opened: a blob
//! of its own) and a small one; `sum` (`cache-trees`' binary) reads
//! them, over `make`'s output at `/in`, and the input at `/in/src`.
//! `make.txt` changes (both execute again), then changes back while the
//! host loses the large file's blob (`Cache::evict`, a test hook that
//! also forgets the results this boot read or stored) and `sum.txt`
//! changes: `make`'s first result is a hit read back from the host,
//! `sum` executes, can't have the large file, and is aborted; `make`
//! executes again, then `sum`. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin_machine::{Kernel, Process, println};
use purebin_posix::fs::{Files, Tree};
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let net = purebin_net::Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs();
    let v0 = Tree::empty()
        .file("/make.txt", b"make\n")
        .file("/sum.txt", b"sum\n");
    let v1 = v0.file("/make.txt", b"make, edited\n");
    let v2 = v0.file("/sum.txt", b"sum, edited\n");
    let input = purebin_timeline::Timeline::new(&[
        ("the input", v0),
        ("/make.txt edited", v1),
        ("/make.txt back, /sum.txt edited; the host lost big.bin", v2),
    ]);
    let make = Tool::new(k, "/bin/make", &["/src"], c_syscalls).files(
        "/bin",
        Tree::empty().file("/make", purebin_machine::include_aligned!("../bin/make")),
    );
    let make = make.run(&[], &[input.into()]);
    let sum = Tool::new(k, "/in/bin/sum", &["/in", "/in/src"], c_syscalls).files(
        "/in/bin",
        Tree::empty().file("/sum", purebin_machine::include_aligned!("../bin/sum")),
    );
    let sum = sum.run(&[], &[make.output().at("/out").into(), input.into()]);
    // The large file's blob: its bytes' SHA-256.
    let big: alloc::vec::Vec<u8> = (0..1536 << 10).map(|i: usize| (i % 251) as u8).collect();
    let blob = purebin_machine::hash::hex(&purebin_machine::hash::sha256(&big)).into_bytes();
    k.exit_code(purebin_run::evaluate(purebin_timeline::steps(
        sum,
        input.len(),
        move |step, _| {
            println!(
                "make: ran {}x, {} cache hits; sum: ran {}x",
                make.executions(),
                make.hits(),
                sum.executions()
            );
            if step == 1 {
                cache.evict(&blob);
            }
            if let Some(label) = input.next(step) {
                println!("-- {label}");
            }
        },
    )));
}

/// What `make` and `sum` (musl, stdio) call, of process `p`.
fn c_syscalls(p: &'static Process, fds: &'static purebin_posix::fd::Fds, files: &'static Files) {
    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_posix::fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT     => files.openat(),
        MKDIRAT    => files.mkdirat(),
        NEWFSTATAT => files.newfstatat(),
        FSTAT      => fds.fstat(),
        FCNTL      => fds.fcntl(),
        GETDENTS64 => fds.getdents64(),
    });
}
