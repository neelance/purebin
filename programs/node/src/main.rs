//! Kernel for `node`: the official Node.js build (dynamically linked, glibc)
//! running `node -e ...` (with V8's JIT and its background threads), then
//! npm's `npm --version` on it. Node and npm are from the Nix binary cache
//! the first time (`purebin_node`). See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;
use purebin_posix::run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let downloads = purebin_fetch::download::Downloads::new(k, purebin_host::cache::open(purebin_host::host_cache!()), purebin_net::Net::new());
    let node = purebin_node::Node::v26(downloads);

    // `node -e`: V8 compiles and collects garbage on background threads,
    // which run in time slices (the timer preempts the main thread). A
    // tool: the Nix store (Node, glibc's loader and its libraries, by
    // full path; mapped in place) its input at /nix/store, and
    // /proc/self/exe in its root; what Node itself needs: the loader,
    // memory, threads, clocks, libuv's event loop, stdio
    // (purebin_node::Node::register; nothing outside the kernel).
    let node_tool = Tool::at(k, "node", node.exe(), &["/nix/store"], move |p, fds, files| node.register(p, fds, files));
    node_tool.root(node.with_exe(purebin_posix::fs::Tree::empty()));
    let e = node_tool.run(&["node", "-e", "console.log(\"Hello from Node\", process.version, 6 * 7)"], &[node.store().into()]);

    // `npm --version`: npm's ~2,000 files at /usr/lib/node_modules/npm, a
    // home directory.
    let npm_tool = Tool::at(k, "npm", node.exe(), &["/nix/store", "/usr/lib/node_modules/npm"], move |p, fds, files| {
        node.register(p, fds, files);
        purebin_machine::syscalls!(p, {
            PREAD64         => fds.pread64(), // npm 10 and 11.19 (Node 22, 24); not npm 11.20

            // Who am I: npm asks for its groups.
            GETGROUPS       => purebin_posix::process::getgroups_none,

            // npm itself: module resolution (statx on many candidate paths), Node's
            // compile cache in /tmp (written with pwritev, then renamed into place),
            // process.ppid, and os.networkInterfaces() (no networking here).
            STATX           => files.statx(),
            MKDIRAT         => files.mkdirat(),
            PWRITEV         => fds.pwritev(),
            RENAMEAT        => files.renameat(),
            GETPPID         => purebin_posix::process::getppid,
            SOCKET          => purebin_posix::no_sockets,
        });
    });
    npm_tool.root(node.with_exe(purebin_posix::fs::Tree::empty().dir("/root"))).env(&["HOME=/root", "PATH=/usr/bin"]);
    let npm = npm_tool.run(&["node", "/usr/lib/node_modules/npm/bin/npm-cli.js", "--version"], &[node.store().into(), node.npm().into()]);

    // One after the other: npm starts once `node -e` ended.
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(e), purebin_posix::evaluate(npm)], |_, _| {}));
}
