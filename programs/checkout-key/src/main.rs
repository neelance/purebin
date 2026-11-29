//! Kernel for runs over a git checkout: the same tool runs over two
//! commits of one repository (one has a file the other hasn't). A commit
//! isn't part of the kernel image when it's given at boot or resolved from
//! a branch, so the cache key must hold what a run read of the tree: the second run must not be the first one's cache
//! hit. A third run over the branch master (resolved by git at boot) is
//! the first one's cache hit, once its tree is there. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, println};
use purebin_posix::fs::{Source, Var};
use purebin_posix::run::Tool;

purebin::entry!(setup);

const URL: &str = "https://github.com/octocat/Hello-World";

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    cache.use_for_runs();
    let net = purebin_net::Net::new();
    let downloads = purebin_fetch::download::Downloads::new(k, cache, net);
    let git = purebin_git::Git::new(k, downloads.nix(), net);
    git.allow(purebin_net::outbound!("github.com", 443));
    // master: README only; the `test` branch's commit adds CONTRIBUTING.md.
    let master = git.checkout(URL, "7fd1a60b01f91b314f59955a4e4d4e80d8edf11d");
    let test = git.checkout(URL, "b3cbd5bbd7e81436d2eee04537ea2b4c0cad4cdf");
    // The branch master: git resolves it at every boot (to master's
    // commit). The run must decide once the tree is there, not before:
    // then it's a's cache hit.
    let branch = git.checkout(URL, "master");
    // "show": the files of the tree at `/src` (it starts once the checkout
    // is there), its script at `/`.
    let script = Source::new();
    script.file("/script.lua", include_bytes!("../files/show.lua"));
    let show = Tool::new(k, "show", purebin_lua::binary(), &["/", "/src"], |p, fds, files| purebin_lua::register(p, fds, files));
    let a = show.run(&["lua", "/script.lua"], &[script.into(), master.into()]);
    let b = show.run(&["lua", "/script.lua"], &[script.into(), test.into()]);
    let c = show.run(&["lua", "/script.lua"], &[script.into(), branch.into()]);
    // The output: the three runs' statuses (b's output read below).
    let ran = purebin::exit_code::first_failure(&[a, b, c]);
    k.exit_code(purebin_timeline::then(ran, move |_| {
        let text = b.tree().read("result.txt");
        let text = text.as_deref().unwrap_or(b"(nothing)\n");
        println!("b's output:");
        for line in core::str::from_utf8(text).unwrap_or("?").lines() {
            println!("{line}");
        }
        for (name, x) in [("a", a), ("b", b), ("c", c)] {
            println!("{name}: ran {}x, {} cache hits", x.executions(), x.hits());
        }
    }));
}
