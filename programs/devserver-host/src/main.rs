//! Kernel for the dev-server scenario on a host directory: npm installs
//! the dependencies of `programs/devserver/app` and a Node server runs it
//! (see `programs/devserver/src/lib.rs`). Edit the files there while it
//! runs: the server restarts when a file it read changes, and npm runs
//! again when `package.json` or `package-lock.json` does. `node_modules`
//! stays inside the VM.
//!
//! xtask prints the URLs, on the Mac's 127.0.0.1. The server answers on port 8080, the dashboard (what each program read
//! and why it restarted) on 7400, the file tree (the app and
//! `node_modules`, live) on 7401. It runs until QEMU is stopped (Ctrl-C).
//!
//! Node and npm aren't embedded. They come from the Nix binary cache
//! (`purebin_node`) through a restricted fetcher program the first time,
//! and from the action cache after that.
//!
//! ```bash
//! cargo xtask run devserver-host --accel
//! ```

#![no_std]
#![no_main]

use purebin_fetch::download::Downloads;
use purebin_host::Host;
use purebin_machine::{Failure, Kernel};
use purebin_net::Net;
use purebin_node::Node;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());

    // Node from the Nix binary cache: the fetcher may connect to
    // cache.nixos.org:443; the kernel checks signatures and hashes.
    let node = Node::v26(Downloads::new(k, cache, net));

    let app = Host::new(purebin_host::host_dir!("../../devserver/app"));
    // With a snapshot label, npm may also install packages the lockfile
    // doesn't pin, resolved from the registry's metadata as it was when
    // first fetched under the label; a new label gets newer versions.
    let s = devserver::setup(k, app, cache, &node, net, Some("2026-11-26"));
    // The server, at the kernel's address on port 8080.
    s.net.reachable_from_host(purebin_net::host_port!(8080));
    // The dashboard and the file tree program it links to; xtask prints
    // where.
    s.dashboard.reachable_from_host();
    s.files.reachable_from_host();
    core::future::pending()
}
