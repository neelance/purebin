//! Kernel for `npm --version`: npm (from the Node.js tarball, downloaded
//! by the kernel) running on the official Node.js build. See NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;


purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    // Node and npm from nodejs.org (the first time; then from the cache).
    let downloads = purebin_fetch::download::Downloads::new(k, purebin_host::cache::open(purebin_host::host_cache!()), purebin_net::Net::new(), purebin_posix::host_entropy!());
    let node = purebin_node::Node::v26(downloads);
    let p = node.program(
        k,
        &["node", "--single-threaded", "/usr/lib/node_modules/npm/bin/npm-cli.js", "--version"],
    );
    p.env(&["HOME=/root", "PATH=/usr/bin"]);

    // Files: a writable root with glibc's loader and Node's libraries
    // (embedded page-aligned, so still mapped in place), a home directory,
    // and npm's ~2,000 files from Node's archive.
    let root = sys::fs::Ram::new();
    root.dir("/root");
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    node.mount(root, files); // the store (Node, its loader and libraries), /proc/self/exe
    files.mount("/usr/lib/node_modules/npm", node.npm());
    let poll = sys::poll::Poll::new(fds);
    let pipes = sys::pipe::Pipes::new(fds);

    // What Node itself needs: the loader, memory, threads, clocks, libuv's
    // event loop, stdio (purebin_node::Node::register; nothing outside the kernel).
    node.register(p, fds, files, poll, pipes);
    purebin::syscalls!(p, {
        PREAD64         => fds.pread64(), // npm 10 and 11.19 (Node 22, 24); not npm 11.20

        // Who am I: npm asks for its groups.
        GETGROUPS       => sys::process::getgroups_none,

        // npm itself: module resolution (statx on many candidate paths), Node's
        // compile cache in /tmp (written with pwritev, then renamed into place),
        // process.ppid, and os.networkInterfaces() (no networking here).
        STATX           => files.statx(),
        MKDIRAT         => files.mkdirat(),
        PWRITEV         => fds.pwritev(),
        RENAMEAT        => files.renameat(),
        GETPPID         => sys::process::getppid,
        SOCKET          => sys::no_sockets,
    });
}
