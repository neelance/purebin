//! Kernel for runs over a tree in the Nix store: the same tool reads
//! npm's `package.json` with npm's tree at `/src`, from Node 26 for one
//! run and Node 24 for the other (as a version chosen by a
//! kernel argument would be, which isn't part of the kernel image). The
//! paths it reads are the same, so the cache key must hold which store
//! path the tree is: the second run must not be the first one's cache
//! hit. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin_machine::{Kernel, println};
use purebin_posix::fs::Var;
use purebin_posix::run::Tool;

purebin_machine::entry!(setup);

/// npm of Node 26 and of Node 24 (`purebin_node`'s pins).
const NPM_26: &str = "/nix/store/qpn3y9jwcdjz6mvvha52nz7z0927q6gi-nodejs-slim-26.13.1-npm";
const NPM_24: &str = "/nix/store/mzmsjj454wk6pgc9slwdz9hqxjmavbcq-nodejs-slim-24.22.2-npm";

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    cache.use_for_runs();
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new());
    let nix = downloads.nix();
    // "version" (`user/version.c`): npm's version from
    // `/src/package.json` (npm's tree there, `lib/node_modules/npm` of its
    // store path); its root a scratch tree.
    let version = Tool::new(k, "version", purebin_machine::include_aligned!("../bin/version"), &["/src"], c_syscalls);
    let src = |npm| nix.closure(npm).tree("lib/node_modules/npm");
    let a = version.run(&["version"], &[src(NPM_26).into()]);
    let b = version.run(&["version"], &[src(NPM_24).into()]);
    // The output: both runs' statuses (b's output, read below).
    let ran = purebin_posix::graph::first_failure(&[a, b]);
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(ran)], move |_, _| {
        let text = b.output().tree().read("/out/result.txt");
        let text = text.as_deref().unwrap_or(b"(nothing)\n");
        println!("b's output: {}", core::str::from_utf8(text).unwrap_or("?").trim_end());
        println!("a: ran {}x, {} cache hits; b: ran {}x, {} cache hits", a.executions(), a.hits(), b.executions(), b.hits());
    }));
}

/// What the C program here (musl, stdio) calls, of process `p`.
fn c_syscalls(p: &purebin_machine::Process, fds: &'static purebin_posix::fd::Fds, files: &'static purebin_posix::fs::Files) {
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
        SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
        IOCTL           => purebin_posix::console::ioctl_not_a_tty,
        OPENAT          => files.openat(),
        READ            => fds.read(),
        WRITEV          => fds.writev(),
        LSEEK           => fds.lseek(),
        CLOSE           => fds.close(),
        MMAP            => purebin_posix::mem::mmap,
        MUNMAP          => purebin_posix::mem::munmap,
        EXIT_GROUP      => purebin_posix::process::exit,
    });
}
