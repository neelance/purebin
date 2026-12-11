//! Kernel for runs over a tree in the Nix store: the same tool reads npm's
//! `package.json` with npm's tree at `/src`, from Node 26 for one run and
//! Node 24 for the other, as a version chosen by a kernel argument would
//! be (which isn't part of the kernel image). The paths it reads are the
//! same, so the cache key must hold which store path the tree is: the
//! second run must not be the first one's cache hit. See NOTES.md.

#![no_std]
#![no_main]

use core::str;

use purebin_fetch::download::Downloads;
use purebin_machine::{Kernel, Process, exit_code, println};
use purebin_net::Net;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree, Var};
use purebin_posix::{fd, mem, process};
use purebin_run::{Tool, graph};

purebin_machine::entry!(setup);

/// npm of Node 26 and of Node 24 (`purebin_node`'s pins).
const NPM_26: &str = purebin_fetch::pin!(aarch64: "/nix/store/iaac79c2rfbw2jh8blhmv5g76nyscxpw-nodejs-slim-26.14.0-npm", x86_64: "/nix/store/lhlka1xrgbi0dic8kak70qmxgi0cn296-nodejs-slim-26.14.0-npm");
const NPM_24: &str = purebin_fetch::pin!(aarch64: "/nix/store/g63fiq0z9fdn2q5gy0n3cn5q0yqmjfcd-nodejs-slim-24.22.3-npm", x86_64: "/nix/store/64xc55msgy0hkw8i7dkwrhd356vnm6q9-nodejs-slim-24.22.3-npm");

fn setup(k: &mut Kernel) {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs();
    let downloads = Downloads::new(k, cache, net);
    let nix = downloads.nix();
    // "version" (`user/version.rs`) prints npm's version from
    // `/src/package.json`, with npm's tree (`lib/node_modules/npm` of its
    // store path) at `/src`.
    let version = Tool::new(k, "/bin/version", &["/src"], c_syscalls).files(
        "/bin",
        Tree::empty().file(
            "/version",
            purebin_machine::include_aligned!("../bin/version"),
        ),
    );
    let src = |npm| nix.closure(npm).tree("lib/node_modules/npm");
    let a = version.run(&[], &[src(NPM_26).into()]);
    let b = version.run(&[], &[src(NPM_24).into()]);
    // Both runs' statuses; b's output is read below.
    let ran = graph::first_failure(&[a, b]);
    k.exit_code(exit_code::phases(
        &[purebin_run::evaluate(ran)],
        move |_, _| {
            let text = b.output().tree().read("/result.txt");
            let text = text.as_deref().unwrap_or(b"(nothing)\n");
            println!(
                "b's output: {}",
                str::from_utf8(text).unwrap_or("?").trim_end()
            );
            println!(
                "a: ran {}x, {} cache hits; b: ran {}x, {} cache hits",
                a.executions(),
                a.hits(),
                b.executions(),
                b.hits()
            );
        },
    ));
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
