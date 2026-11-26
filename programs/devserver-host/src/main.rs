//! Kernel for the dev-server scenario on a host directory: npm installs
//! the dependencies of `programs/devserver/app` and a Node server runs
//! it (see `programs/devserver/src/scenario.rs`). Edit the files there
//! while it runs: the server restarts when a file it read changes, npm
//! runs again when `package.json` or `package-lock.json` does.
//! `node_modules` stays inside the VM. The kernel gets an address of its
//! own (vmnet-helper; xtask prints it): the server answers on port 8080,
//! the dashboard (what each program read and why it restarted) on 7000,
//! the file tree (the app and `node_modules`, live) on 7001. Runs until
//! QEMU is stopped (Ctrl-C).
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
    // The server, at the kernel's address on port 8080.
    s.net.reachable_from_host(purebin_net::host_port!(8080));
    // The dashboard and the file tree program it links to (xtask prints
    // where).
    s.dashboard.reachable_from_host();
    s.files.reachable_from_host();
}
