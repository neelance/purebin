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

use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::fs::{Source, Var};
use sys::run::Tool;

purebin::entry!(setup);

/// npm of Node 26 and of Node 24 (`purebin_node`'s pins).
const NPM_26: &str = "/nix/store/qpn3y9jwcdjz6mvvha52nz7z0927q6gi-nodejs-slim-26.13.1-npm";
const NPM_24: &str = "/nix/store/mzmsjj454wk6pgc9slwdz9hqxjmavbcq-nodejs-slim-24.22.2-npm";

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    cache.use_for_runs();
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new());
    let nix = downloads.nix();
    // "version": npm's version from `/src/package.json` (npm's tree there,
    // `lib/node_modules/npm` of its store path), its script at `/`.
    let script = Source::new();
    script.file("/script.lua", include_bytes!("../files/version.lua"));
    let version = Tool::new(k, "version", purebin_lua::binary(), &["/", "/src"], |p, fds, files| purebin_lua::register(p, fds, files));
    let src = |npm| nix.closure(npm).tree("lib/node_modules/npm");
    let a = version.run(&["lua", "/script.lua"], &[script.into(), src(NPM_26).into()]);
    let b = version.run(&["lua", "/script.lua"], &[script.into(), src(NPM_24).into()]);
    // The output: both runs' statuses (b's output, read below).
    let ran = purebin::exit_code::first_failure(&[a, b]);
    k.exit_code(purebin_timeline::then(ran, move |_| {
        let text = b.tree().read("result.txt");
        let text = text.as_deref().unwrap_or(b"(nothing)\n");
        println!("b's output: {}", core::str::from_utf8(text).unwrap_or("?").trim_end());
        println!("a: ran {}x, {} cache hits; b: ran {}x, {} cache hits", a.executions(), a.hits(), b.executions(), b.hits());
    }));
}
