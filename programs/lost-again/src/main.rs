//! Kernel for a run that executes again while its result stands, since
//! the action cache lost a file of its output that a program waits for.
//! `make` writes a 1.5 MiB file, `read` reads it; both are `step`
//! (`user/step.rs`), and at most one execution of the tool is allowed at
//! once, which `read` takes while it waits for `make`. There are four
//! pairs: `make` makes the same output again, one with another file
//! beside the lost one, one with another file in the lost one's place, or
//! none, as it fails. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use core::str;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use purebin_machine::{Errno, Failure, Kernel, Process, hash, println};
use purebin_net::Net;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Source, Tree};
use purebin_posix::{fd, mem, process, time};
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs();
    let version = |make, read| Tree::empty().file("/make.txt", make).file("/read.txt", read);
    let input = Source::new();
    input.set(version(b"1 ", b"first\n"));
    let bin = Tree::empty().file("/step", purebin_machine::include_aligned!("../bin/step"));
    let pairs = [
        ("the same", &["make"][..], any_time as Setup),
        ("another stamp", &["make", "stamp"], any_time),
        ("all another", &["make", "all"], any_time),
        ("a failure", &["make", "fail"], not_the_third_time),
    ]
    .map(|(name, args, setup)| {
        let step = Tool::new(k, "/bin/step", setup)
            .mount("/src", input)
            .mount_read_only("/bin", bin.clone())
            .max_executions(1);
        let make = step.run(args);
        (name, make, step.mount("/in", make).run(&["read", name]))
    });
    async move {
        let reads = pairs.map(|(_, _, read)| read);
        let report = async || {
            for (name, make, read) in pairs {
                let tree = purebin_run::tree(read.output()).await;
                let out = tree.ok().and_then(|t| t.read("/read.txt"));
                let out = out.as_deref().and_then(|b| str::from_utf8(b).ok());
                println!(
                    "{name}: make ran {}x, read {}x: {}",
                    make.executions(),
                    read.executions(),
                    out.unwrap_or("nothing").trim_end()
                );
            }
        };
        purebin_run::first_failure(&reads).await?;
        report().await;
        let mut blobs = alloc::vec::Vec::new();
        for (_, make, _) in pairs {
            let out = purebin_run::tree(make.output()).await?;
            let big = out.read("/out/big.bin").expect("make wrote it");
            blobs.push(hash::hex(&hash::sha256(&big)).into_bytes());
        }

        println!("-- /make.txt edited");
        input.set(version(b"2 ", b"second\n"));
        purebin_run::first_failure(&reads).await?;
        report().await;

        println!("-- /make.txt back, /read.txt edited; the host lost each big.bin");
        for blob in &blobs {
            cache.evict(blob);
        }
        input.set(version(b"1 ", b"third\n"));
        // The last one's is behind a failure: the report says it.
        let _ = purebin_run::first_failure(&reads).await;
        report().await;

        println!("-- /make.txt another, for the first version's output");
        input.set(version(b"1 again", b"fourth\n"));
        purebin_run::first_failure(&reads).await?;
        report().await;
        for (name, make, _) in pairs {
            let code = purebin_machine::exit::code(purebin_run::wait(make).await);
            println!("{name}: make hit {}x, exit {code}", make.hits());
        }
        Ok(())
    }
}

type Setup = fn(&'static Process, &'static Fds, &'static Files);

fn any_time(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    c_syscalls(p, fds, files);
    purebin_machine::syscalls!(p, { CLOCK_GETTIME => time::clock_gettime });
}

/// The time can't be had in the third execution. musl asks again after an
/// error, so that is two calls.
fn not_the_third_time(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    c_syscalls(p, fds, files);
    purebin_machine::syscalls!(p, {
        CLOCK_GETTIME => |ctx, args| {
            static CALLS: AtomicU32 = AtomicU32::new(0);
            if matches!(CALLS.fetch_add(1, Relaxed), 2 | 3) {
                return Err(Errno::EPERM);
            }
            time::clock_gettime(ctx, args)
        },
    });
}

/// What `step` (musl) calls, but for the time.
fn c_syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT  => files.openat(),
        MKDIRAT => files.mkdirat(),
    });
}
