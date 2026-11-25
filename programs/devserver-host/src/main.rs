//! Kernel for the dev-server scenario on a host directory: npm installs
//! the dependencies of `programs/devserver/app` and a Node server runs
//! it (see `programs/devserver/src/scenario.rs`). Edit the files there
//! while it runs: the server restarts when a file it read changes, npm
//! runs again when `package.json` or `package-lock.json` does.
//! `node_modules` stays inside the VM. The server answers on
//! http://127.0.0.1:8080/ on the Mac; the dashboard (what each program
//! read and why it restarted, the app and `node_modules` live) on
//! http://127.0.0.1:7000/. Runs until QEMU is stopped (Ctrl-C).
//!
//! Node and npm aren't embedded: the official Node build is downloaded
//! from nodejs.org (pinned by its SHA-256) by a restricted fetcher
//! program the first time; after that they come from the action cache.
//!
//! ```bash
//! cargo xtask run devserver-host --accel
//! ```

#![no_std]
#![no_main]

#[path = "../../devserver/src/scenario.rs"]
mod scenario;
#[path = "../../node/src/dist.rs"]
mod dist;

use purebin::Kernel;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let net = purebin_net::Net::new();

    // Node from nodejs.org: the fetcher may connect to nodejs.org:443 and
    // write to its own /out; the kernel checks the archive's SHA-256.
    let node = dist::Node::download(purebin_fetch::download::Downloads::new(k, cache, net, purebin_posix::host_entropy!()));

    let app = purebin_host::Host::new(purebin_host::host_dir!("../../devserver/app"));
    let s = scenario::setup(k, app, cache, &node, net);
    // http://127.0.0.1:8080/ on the Mac reaches the server.
    s.net.forward_from_host(purebin_net::host_port!(8080));
    // The dashboard: http://127.0.0.1:7000/ on the Mac.
    s.net.forward_from_host(purebin_net::host_port!(7000));
}
