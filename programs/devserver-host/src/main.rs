//! Kernel for the dev-server scenario on a host directory: npm installs
//! the dependencies of `programs/devserver/app` and a Node server runs
//! it (see `programs/devserver/src/scenario.rs`). Edit the files there
//! while it runs: the server restarts when a file it read changes, npm
//! runs again when `package.json` or `package-lock.json` does.
//! `node_modules` stays inside the VM. The server answers on
//! http://127.0.0.1:8080/ on the Mac (xtask fails if that port is taken);
//! the dashboard (what each program read and why it restarted, the app
//! and `node_modules` live) on a free port xtask prints. Runs until QEMU
//! is stopped (Ctrl-C).
//!
//! Node and npm aren't embedded: they come from the Nix binary cache
//! (`purebin_node`) through a restricted fetcher program the first time;
//! after that from the action cache.
//!
//! ```bash
//! cargo xtask run devserver-host --accel
//! ```

#![no_std]
#![no_main]

#[path = "../../devserver/src/scenario.rs"]
mod scenario;

use purebin::Kernel;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let net = purebin_net::Net::new();

    // Node from the Nix binary cache: the fetcher may connect to
    // cache.nixos.org:443; the kernel checks signatures and hashes.
    let node = purebin_node::Node::v26(purebin_fetch::download::Downloads::new(k, cache, net, purebin_posix::host_entropy!()));

    let app = purebin_host::Host::new(purebin_host::host_dir!("../../devserver/app"));
    let s = scenario::setup(k, app, cache, &node, net);
    // http://127.0.0.1:8080/ on the Mac reaches the server.
    s.net.forward_from_host(purebin_net::host_port!(8080));
    // The dashboard and the file tree program it links to (xtask prints
    // where).
    s.dashboard.forward_from_host();
    s.files.forward_from_host();
}
