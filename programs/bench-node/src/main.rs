//! Kernel for a benchmark: Node (`purebin_node`, V8) running
//! `files/bench.js` twice, with V8's JIT and with `--jitless` (V8's
//! interpreter only), one run after the other. The output is timings:
//! not a test. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;
use purebin_posix::run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let downloads = purebin_fetch::download::Downloads::new(k, purebin_host::cache::open(purebin_host::host_cache!()), purebin_net::Net::new());
    let node = purebin_node::Node::v26(downloads);
    // Node as a tool: the store (Node, its loader and libraries) at
    // /nix/store, the script and /proc/self/exe in its root.
    let tool = Tool::at(k, "node", node.exe(), &["/nix/store"], move |p, fds, files| {
        node.register(p, fds, files);
        // Running a script file: Node looks it up as a module.
        purebin_machine::syscalls!(p, {
            STATX => files.statx(),
        });
    });
    tool.root(node.with_exe(purebin_posix::fs::Tree::empty().file("/bench.js", include_bytes!("../files/bench.js"))));
    // The second run once the first ended, so they don't share the CPU:
    // the same script with V8's interpreter only.
    let jit = tool.run(&["node", "/bench.js"], &[node.store().into()]);
    let jitless = tool.run(&["node", "--jitless", "/bench.js"], &[node.store().into()]);
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(jit), purebin_posix::evaluate(jitless)], |_, _| {}));
}
