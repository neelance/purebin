//! Kernel for `npm install`: npm installs a small project's dependencies
//! (is-odd, is-number, semver) from a registry mirror the kernel serves
//! (the tarballs the lockfile pins, fetched and cached by the kernel), and
//! the resulting `node_modules` tree is compared with Linux's. See
//! NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    // Node and npm from nodejs.org (the first time; then from the cache).
    let downloads = purebin_fetch::download::Downloads::new(k, purebin_host::cache::open(purebin_host::host_cache!()), purebin_net::Net::new());
    let node = purebin_node::Node::v26(downloads);

    // The project at /proj, which npm writes over in its layer (its
    // cache and logs go to /tmp).
    let proj = purebin_posix::fs::Tree::empty().file("/package.json", include_bytes!("../files/package.json")).file("/package-lock.json", include_bytes!("../files/package-lock.json"));
    // npm as a tool's run (purebin_node::Node::npm_tool): the Nix store
    // (Node, its loader and libraries) and npm's ~2,000 files its inputs,
    // and the project; its registry a mirror of registry.npmjs.org's
    // tarballs, in a `Net` of its own (from the host cache, or fetched by
    // the kernel; the fetcher is made before npm, whose exit code is the
    // kernel's).
    let npm = node.npm_tool(k, purebin_node::Registry::lockfile(), &["/proj"], |_, _, _| {});
    let run = npm.run(&["install", "--prefix", "/proj", "--silent"], &[proj.into()]);
    // Its status; once known, what npm installed (its output), compared
    // with programs/npm-install/expected_files/.
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(run)], move |_, _| {
        let out = purebin_posix::fs::Var::tree(run.output());
        purebin_posix::fs::export_tree_from(&out, "/proj/node_modules");
        purebin_posix::fs::export_from(&out, "/proj/package-lock.json");
    }));
}
