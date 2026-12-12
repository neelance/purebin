//! Kernel for a benchmark: Node (`purebin_node`, V8) running
//! `files/bench.js` twice, with V8's JIT and with `--jitless` (V8's
//! interpreter only), one run after the other. The output is timings, so
//! it isn't a test. See NOTES.md.

#![no_std]
#![no_main]

use purebin_fetch::download::Downloads;
use purebin_machine::Kernel;
use purebin_net::Net;
use purebin_node::Node;
use purebin_posix::fs::Tree;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    let downloads = Downloads::new(k, cache, net);
    let node = Node::v26(downloads);
    // The script is one of the tool's own files.
    let tool = node.node_tool(k, &["/nix/store"], |_, _, _| {});
    tool.files(
        "/bench",
        Tree::empty().file("/bench.js", include_bytes!("../files/bench.js")),
    );
    // The second run, with V8's interpreter only, starts once the first
    // ended, so they don't share the CPU.
    let jit = tool.run(&["/bench/bench.js"], &[node.store().into()]);
    let jitless = tool.run(&["--jitless", "/bench/bench.js"], &[node.store().into()]);
    purebin_run::task(async move {
        purebin_run::wait(jit).await;
        purebin_run::wait(jitless).await
    })
}
