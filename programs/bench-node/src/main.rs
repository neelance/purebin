//! Kernel for a benchmark: Node (`purebin_node`, V8) running
//! `files/bench.js` twice, with V8's JIT and with `--jitless` (V8's
//! interpreter only), one run after the other. The output is timings:
//! not a test. See NOTES.md.

#![no_std]
#![no_main]

use purebin::Kernel;
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let downloads = purebin_fetch::download::Downloads::new(k, purebin_host::cache::open(purebin_host::host_cache!()), purebin_net::Net::new());
    let node = purebin_node::Node::v26(downloads);
    let p = node.program(k, &["node", "/bench.js"]);
    // The script under an empty root, with the store (Node, its loader and
    // libraries) and /proc/self/exe.
    let root = sys::fs::Ram::new();
    root.file("/bench.js", include_bytes!("../files/bench.js"));
    let (fds, files) = node.files(p, root);
    node.register(p, fds, files);
    // Running a script file: Node looks it up as a module.
    purebin::syscalls!(p, {
        STATX => files.statx(),
    });
    // The second run (once the first ended, so they don't share the CPU):
    // the same script with V8's interpreter only.
    k.exit_code(purebin_timeline::steps(p, 2, move |step, _| {
        if step == 0 {
            p.set_argv(&["node", "--jitless", "/bench.js"]);
            p.rerun();
        }
    }));
}
