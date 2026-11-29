//! Kernel for `lua`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin::Kernel;
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = purebin_lua::program(k, &["lua", "/bench.lua"]);

    // Files (a writable file system in RAM at /), file descriptors (stdin,
    // stdout, stderr, open files) and the path syscalls over them.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, root);
    root.file("/bench.lua", include_bytes!("../files/bench.lua"));

    purebin_lua::register(p, fds, files);
    k.exit_code(p);
}
