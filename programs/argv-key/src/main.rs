//! Kernel for runs of a tool that differ only in their arguments: `a`
//! and `b` are runs of the tool "echo" with argv `one` and `two` and
//! nothing else to read. Arguments are part of what a run does, so `b`
//! must execute, not be `a`'s cache hit. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::fs::{Source, Var};
use sys::run::Tool;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    cache.use_for_runs();
    // "echo": Lua writing `word` into `/out/said.txt`, its script at `/`.
    let script = Source::new();
    script.file("/script.lua", include_bytes!("../files/echo.lua"));
    let echo = Tool::new(k, "echo", purebin_lua::binary(), &["/"], |p, fds, files| purebin_lua::register(p, fds, files));
    let a = echo.run(&["lua", "/script.lua", "one"], &[script.into()]);
    let b = echo.run(&["lua", "/script.lua", "two"], &[script.into()]);
    // The output: both runs' statuses (b's output, read below).
    let ran = purebin::exit_code::first_failure(&[a, b]);
    k.exit_code(purebin_timeline::then(ran, move |_| {
        let said = b.tree().read("said.txt");
        let said = said.as_deref().unwrap_or(b"(nothing)\n");
        println!("b said: {}", core::str::from_utf8(said).unwrap_or("?").trim_end());
        println!("a: ran {}x, {} cache hits; b: ran {}x, {} cache hits", a.executions(), a.hits(), b.executions(), b.hits());
    }));
}
