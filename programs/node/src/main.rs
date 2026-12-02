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
    let node_tool = Tool::new(k.program_at("node", node.exe()), &["/nix/store"], move |p, fds, files| node.register(p, fds, files));
    node_tool.root(node.with_exe(purebin_posix::fs::Tree::empty()));
    let e = node_tool.run(&["node", "-e", "console.log(\"Hello from Node\", process.version, 6 * 7)"], &[node.store().into()]);

    // `npm --version`: npm's ~2,000 files at /usr/lib/node_modules/npm, a
    // home directory, no sockets (purebin_node::Node::npm_tool).
    let npm = node.npm_tool(k, None, &[], |_, _, _| {}).run(&["--version"], &[]);

    // One after the other: npm starts once `node -e` ended.
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(e), purebin_posix::evaluate(npm)], |_, _| {}));
}
