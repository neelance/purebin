//! Kernel for `node`: the official Node.js build (dynamically linked, glibc)
//! running `node --single-threaded -e ...` (with V8's JIT). Node is
//! from the Nix binary cache the first time (`purebin_node`). See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;


purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let downloads = purebin_fetch::download::Downloads::new(k, purebin_host::cache::open(purebin_host::host_cache!()), purebin_net::Net::new(), purebin_posix::host_entropy!());
    let node = purebin_node::Node::v26(downloads);
    let p = node.program(
        k,
        // --single-threaded: V8 compiles and collects garbage on the main
        // thread. Its background threads would only run when the main
        // thread makes a syscall (no preemption), so optimized code would
        // arrive too late to matter (see NOTES.md).
        &["node", "--single-threaded", "-e", "console.log(\"Hello from Node\", process.version, 6 * 7)"],
    );

    // Files: the Nix store (Node, glibc's loader and its libraries, by
    // full path; mapped in place) under an empty root.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    node.mount(root, files); // the store (Node, its loader and libraries), /proc/self/exe
    let poll = sys::poll::Poll::new(fds);
    let pipes = sys::pipe::Pipes::new(fds);

    // What Node itself needs: the loader, memory, threads, clocks, libuv's
    // event loop, stdio (purebin_node::Node::register; nothing outside the kernel).
    node.register(p, fds, files, poll, pipes);
}
