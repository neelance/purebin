//! Kernel for `npm install`: npm installs a small project's dependencies
//! (is-odd, is-number, semver) from a registry mirror the kernel serves
//! (the tarballs the lockfile pins, fetched and cached by the kernel), and
//! the resulting `node_modules` tree is compared with Linux's. See
//! NOTES.md.

#![no_std]
#![no_main]

#[allow(unused_imports)]
use purebin::{Ctx, Errno, Kernel, SysResult, nr};
use purebin_posix as sys;


purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    // Node and npm from nodejs.org (the first time; then from the cache).
    let downloads = purebin_fetch::download::Downloads::new(k, purebin_host::cache::open(purebin_host::host_cache!()), purebin_net::Net::new(), purebin_posix::host_entropy!());
    let node = purebin_node::Node::v26(downloads);

    // Files: a writable root with glibc's loader and Node's libraries
    // (embedded page-aligned, so still mapped in place), a home directory,
    // and npm's ~2,000 files from Node's archive.
    let root = sys::fs::Ram::new();
    root.dir("/root");
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    node.mount(root, files); // the store (Node, its loader and libraries), /proc/self/exe
    files.mount("/usr/lib/node_modules/npm", node.npm());
    // The project (npm's cache and logs go to /tmp).
    root.file("/proj/package.json", include_bytes!("../files/package.json"));
    root.file("/proj/package-lock.json", include_bytes!("../files/package-lock.json"));
    // npm's registry: a mirror of registry.npmjs.org's tarballs, in a `Net`
    // of its own (from the host cache, or fetched by the kernel; the
    // fetcher is made before npm, whose exit code is the kernel's).
    let registry = node.npm_registry();
    let p = node.program(
        k,
        &[
            "node",
            "--single-threaded",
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
    );
    p.env(&["HOME=/root", "PATH=/usr/bin"]);

    // What npm installed, compared with programs/npm-install/expected_files/.
    files.export_tree("/proj/node_modules");
    files.export("/proj/package-lock.json");
    let poll = sys::poll::Poll::new(fds);
    let pipes = sys::pipe::Pipes::new(fds);

    // What Node itself needs: the loader, memory, threads, clocks, libuv's
    // event loop, stdio (purebin_node::Node::register; nothing outside the kernel).
    node.register(p, fds, files, poll, pipes);
    // Sockets in the registry's `Net`: the mirror and nothing else.
    purebin_net::Sockets::new(registry, fds).register(p);
    purebin::syscalls!(p, {
        // Who am I: npm asks for its groups.
        GETGROUPS         => sys::process::getgroups_none,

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
        GETPPID           => sys::process::getppid,

        // npm install: its cache in /tmp (pread64, listing directories),
        // extracting the packages into /proj/node_modules, linking
        // .bin/semver and marking it executable, timing and resource reports.
        GETDENTS64        => fds.getdents64(),
        PREAD64           => fds.pread64(),
        SYMLINKAT         => files.symlinkat(),
        // Shortcut: modes aren't kept (npm marks bin scripts executable).
        FCHMODAT          => files.fchownat_fchmodat_ignore(),
        UMASK             => sys::process::umask,
        GETRUSAGE         => sys::process::getrusage,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
    });
}
