//! Kernel for `npm install`: npm installs a small project's dependencies
//! (is-odd, is-number, semver) from a registry mirror the kernel serves
//! (the tarballs the lockfile pins, fetched and cached by the kernel), and
//! the resulting `node_modules` tree is compared with Linux's. See
//! NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;
use purebin_posix::run::Tool;


purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    // Node and npm from nodejs.org (the first time; then from the cache).
    let downloads = purebin_fetch::download::Downloads::new(k, purebin_host::cache::open(purebin_host::host_cache!()), purebin_net::Net::new());
    let node = purebin_node::Node::v26(downloads);

    // Files: a writable root with a home directory, the Nix store (Node,
    // glibc's loader, its libraries) and npm's ~2,000 files.
    let root = purebin_posix::fs::Tree::empty().dir("/root");
    // The project (npm's cache and logs go to /tmp).
    let root = root.file("/proj/package.json", include_bytes!("../files/package.json"));
    let root = root.file("/proj/package-lock.json", include_bytes!("../files/package-lock.json"));
    // npm's registry: a mirror of registry.npmjs.org's tarballs, in a `Net`
    // of its own (from the host cache, or fetched by the kernel; the
    // fetcher is made before npm, whose exit code is the kernel's).
    let registry = node.npm_registry();
    // npm as a tool's run: its inputs the Nix store (Node, its loader and
    // libraries) and npm's files; the project in its root, which it
    // writes over in its layer.
    let tool = Tool::at(k, "npm", node.exe(), &["/nix/store", "/usr/lib/node_modules/npm"], move |p, fds, files| {
        // What Node itself needs: the loader, memory, threads, clocks, libuv's
        // event loop, stdio (purebin_node::Node::register; nothing outside the kernel).
        node.register(p, fds, files);
        // Sockets in the registry's `Net`: the mirror and nothing else.
        purebin_net::Sockets::new(registry, fds).register(p);
        purebin_machine::syscalls!(p, {
            // Who am I: npm asks for its groups.
            GETGROUPS         => purebin_posix::process::getgroups_none,

            // npm itself: module resolution (statx on many candidate paths), Node's
            // compile cache in /tmp (written with pwritev, then renamed into place),
            // process.ppid, and os.networkInterfaces() (no networking here).
            STATX             => files.statx(),
            MKDIRAT           => files.mkdirat(),
            PWRITEV           => fds.pwritev(),
            RENAMEAT          => files.renameat(),
            // A failed install removes what it extracted (e.g. a package the
            // kernel couldn't fetch: npm reports it isn't cached).
            UNLINKAT          => files.unlinkat(),
            GETPPID           => purebin_posix::process::getppid,

            // npm install: its cache in /tmp (pread64, listing directories),
            // extracting the packages into /proj/node_modules, linking
            // .bin/semver and marking it executable, timing and resource reports.
            GETDENTS64        => fds.getdents64(),
            PREAD64           => fds.pread64(),
            SYMLINKAT         => files.symlinkat(),
            // Shortcut: modes aren't kept (npm marks bin scripts executable).
            FCHMODAT          => files.fchownat_fchmodat_ignore(),
            UMASK             => purebin_posix::process::umask,
            GETRUSAGE         => purebin_posix::process::getrusage,
        });
    });
    tool.root(node.with_exe(root)).env(&["HOME=/root", "PATH=/usr/bin"]);
    let run = tool.run(
        &[
            "node",
            "/usr/lib/node_modules/npm/bin/npm-cli.js",
            "install",
            "--registry",
            purebin_node::NPM_REGISTRY,
            "--prefix",
            "/proj",
            "--cache",
            "/tmp/npm-cache",
            "--logs-dir",
            "/tmp/npm-logs",
            "--no-audit",
            "--no-fund",
            "--no-update-notifier",
            "--silent",
        ],
        &[node.store().into(), node.npm().into()],
    );
    // Its status; once known, what npm installed (its output), compared
    // with programs/npm-install/expected_files/.
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(run)], move |_, _| {
        let out = purebin_posix::fs::Var::tree(run.output());
        purebin_posix::fs::export_tree_from(&out, "/proj/node_modules");
        purebin_posix::fs::export_from(&out, "/proj/package-lock.json");
    }));
}
