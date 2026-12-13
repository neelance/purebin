//! Kernel for a run that decides on an identity, without the contents.
//! `make` (`lost-blob`'s binary) writes a 1.5 MiB output, and `sum`
//! (`cache-trees`' binary) reads it, cached as one (`fs::cache_as_one`),
//! with the input. `make.txt` changes, and both execute again. Then it
//! changes back while this boot forgets its results (`Cache::evict` of no
//! blob). `make`'s first result is a hit read back from the host, known by
//! its hash. `sum`'s first result holds by the identity of `make`'s
//! output's `/out` (a `(hash, path)` record), without reading `make`'s
//! contents. Then `sum.txt` changes, also forgotten: `sum` executes, over
//! the part of `make`'s output it used, which alone was stored: another
//! run given all of it didn't read it. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Kernel, Process, println};
use purebin_net::Net;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Source, Tree, Var};
use purebin_posix::{fd, fs, mem, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs();
    let v0 = Tree::empty()
        .file("/make.txt", b"make\n")
        .file("/sum.txt", b"sum\n");
    let v1 = v0.file("/make.txt", b"make, edited\n");
    let v2 = v0.file("/sum.txt", b"sum, edited\n");
    let input = Source::new();
    input.set(v0.clone());
    let edits = [
        ("/make.txt edited", v1),
        ("/make.txt back; this boot's results forgotten", v0),
        ("/sum.txt edited; this boot's results forgotten", v2),
    ];
    let bin = Tree::empty().file(
        "/make",
        purebin_machine::include_aligned!("../../lost-blob/bin/make"),
    );
    let make = Tool::new(k, "/bin/make", c_syscalls)
        .mount("/src", input)
        .mount_read_only("/bin", bin.clone())
        .run(&[]);
    // `make` again, given all of the first's output, which it doesn't read.
    let again = Tool::new(k, "/bin/make", c_syscalls)
        .mount("/src", input)
        .mount("/given", make.output())
        .mount_read_only("/bin", bin)
        .run(&[]);
    let out = fs::cache_as_one(make.output().at("/out"));
    let sum = Tool::new(k, "/in/bin/sum", c_syscalls)
        .mount("/in", out)
        .mount("/in/src", input)
        .mount_read_only(
            "/in/bin",
            Tree::empty().file(
                "/sum",
                purebin_machine::include_aligned!("../../cache-trees/bin/sum"),
            ),
        )
        .run(&[]);
    async move {
        let mut edits = edits.into_iter();
        let mut step = 0;
        loop {
            let status = purebin_run::wait(sum).await;
            println!(
                "make: ran {}x, {} hits; sum: ran {}x, {} hits; make's contents read {}x",
                make.executions(),
                make.hits(),
                sum.executions(),
                sum.hits(),
                cache.contents_read()
            );
            if step == 0 {
                // Only the part `sum` read is stored, not all of `make`'s
                // output, which `again` was given but didn't read.
                if purebin_run::wait(again).await != 0 {
                    return 1;
                }
                let all = make.output().tree();
                println!(
                    "make's output stored: all of it {}, its /out {}",
                    cache.contents_kept(&all.hash()),
                    cache.contents_kept(&all.at("/out").hash())
                );
            }
            if step >= 1 {
                cache.evict(b"none");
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
