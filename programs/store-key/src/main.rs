//! Kernel for a cached action over a tree in the Nix store: the same
//! action reads npm's `package.json` with npm's tree at `/src`, from Node
//! 26 for one program and Node 24 for the other (as a version chosen by a
//! kernel argument would be, which isn't part of the kernel image). The
//! paths it reads are the same, so the action's cache key must hold which
//! store path the tree is: the second program must not be the first one's
//! cache hit. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, println};
use purebin_fetch::nix::Nix;
use purebin_host::cache::Cache;
use purebin_posix::rerun::Action;
use purebin_posix as sys;
use sys::fs::{Files, Output, Publish, Ram};

purebin::entry!(setup);

/// The cached action "version": npm's version in `/src/package.json`,
/// with the tree of store path `npm` (its `lib/node_modules/npm`) at
/// `/src`.
fn version(k: &mut Kernel, cache: &'static Cache, nix: &'static Nix, name: &'static str, npm: &str) -> (&'static Action, &'static Output) {
    let closure = nix.closure(npm);
    let p = purebin_lua::program(k, &["lua", "/script.lua"]);
    p.named(name);
    let root = Ram::new();
    root.file("/script.lua", include_bytes!("../files/version.lua"));
    let fds = sys::fd::Fds::new(p);
    let files = Files::new(fds, root);
    files.mount("/src", closure.tree("lib/node_modules/npm"));
    let out = Output::new(Publish::Exit);
    files.output("/out", out);
    purebin_lua::register(p, fds, files);
    (cache.action("version", p, files, out), out)
}

/// npm of Node 26 and of Node 24 (`purebin_node`'s pins).
const NPM_26: &str = "/nix/store/qpn3y9jwcdjz6mvvha52nz7z0927q6gi-nodejs-slim-26.13.1-npm";
const NPM_24: &str = "/nix/store/mzmsjj454wk6pgc9slwdz9hqxjmavbcq-nodejs-slim-24.22.2-npm";

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new(), purebin_posix::host_entropy!());
    let nix = downloads.nix();
    let (a, _) = version(k, cache, nix, "a", NPM_26);
    let (b, b_out) = version(k, cache, nix, "b", NPM_24);
    // The output: both actions' statuses (b's output read below).
    let ran = purebin::exit_code::first_failure(&[a, b]);
    k.exit_code(purebin_timeline::then(ran, move |_| {
        let text = sys::fs::Var::tree(b_out).read("result.txt");
        let text = text.as_deref().unwrap_or(b"(nothing)\n");
        println!("b's output: {}", core::str::from_utf8(text).unwrap_or("?").trim_end());
        println!("a: ran {}x, {} cache hits; b: ran {}x, {} cache hits", a.runs(), a.hits(), b.runs(), b.hits());
    }));
}
