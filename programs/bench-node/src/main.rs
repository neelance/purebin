//! Kernel for a benchmark: Node (`purebin_node`, V8) running
//! `files/bench.js` twice, with V8's JIT and with `--jitless` (V8's
//! interpreter only), one run after the other. The output is timings:
//! not a test. See NOTES.md.

#![no_std]
#![no_main]

use purebin_fetch::download::Downloads;
use purebin_machine::{Kernel, exit_code};
use purebin_net::Net;
use purebin_node::Node;
use purebin_posix::fs::Tree;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    let downloads = Downloads::new(k, cache, net);
    let node = Node::v26(downloads);
    // Node as a tool (the store at /nix/store), the script one of its own
    // files.
    let tool = node.node_tool(k, &["/nix/store"], |_, _, _| {});
    tool.files(
        "/bench",
        Tree::empty().file("/bench.js", include_bytes!("../files/bench.js")),
    );
    // The second run once the first ended, so they don't share the CPU:
    // the same script with V8's interpreter only.
    let jit = tool.run(&["/bench/bench.js"], &[node.store().into()]);
    let jitless = tool.run(&["--jitless", "/bench/bench.js"], &[node.store().into()]);
    k.exit_code(exit_code::phases(
        &[purebin_run::evaluate(jit), purebin_run::evaluate(jitless)],
        |_, _| {},
    ));
}
