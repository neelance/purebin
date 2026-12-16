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
use purebin_machine::{Failure, Kernel, Process, println};
use purebin_net::Net;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::{fd, fs, mem, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

/// npm of Node 26 and of Node 24 (`purebin_node`'s pins).
const NPM_26: &str = purebin_fetch::pin!(aarch64: "/nix/store/iaac79c2rfbw2jh8blhmv5g76nyscxpw-nodejs-slim-26.14.0-npm", x86_64: "/nix/store/lhlka1xrgbi0dic8kak70qmxgi0cn296-nodejs-slim-26.14.0-npm");
const NPM_24: &str = purebin_fetch::pin!(aarch64: "/nix/store/g63fiq0z9fdn2q5gy0n3cn5q0yqmjfcd-nodejs-slim-24.22.3-npm", x86_64: "/nix/store/64xc55msgy0hkw8i7dkwrhd356vnm6q9-nodejs-slim-24.22.3-npm");

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs();
    let downloads = Downloads::new(k, cache, net);
    let nix = downloads.nix();
    // "version" (`user/version.rs`) prints npm's version from
    // `/src/package.json`, with npm's tree (`lib/node_modules/npm` of its
    // store path) at `/src`.
    let version = Tool::new(k, "/bin/version", c_syscalls).mount_read_only(
        "/bin",
        Tree::empty().file(
            "/version",
            purebin_machine::include_aligned!("../bin/version"),
        ),
    );
    let src = |npm| nix.closure(npm).tree("lib/node_modules/npm");
    let a = version.mount_read_only("/src", src(NPM_26)).run(&[]);
    // The same directory, cut from the store: a run asks for its identity
    // before the store path is fetched.
    let npm_24 = nix.closure(NPM_24);
    let in_store = npm_24.file("lib/node_modules/npm").strip_prefix("/nix/store");
    let cut = fs::at(npm_24.store(), in_store.expect("a path in the store"));
    let b = version.mount_read_only("/src", cut).run(&[]);
    // Both runs' statuses; b's output is read below.
    let ran = [a, b];
    async move {
        purebin_run::first_failure(&ran).await?;
        let text = purebin_run::tree(b.output()).await?.read("/result.txt");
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
        Ok(())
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
