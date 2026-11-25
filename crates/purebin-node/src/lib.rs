//! Node.js for Linux on arm64 from nixpkgs (`nodejs-slim_22`, `_24` and
//! `_26`, each with its npm: [`V22`], [`V24`], [`V26`]), fetched from the Nix binary cache
//! (`purebin_fetch::nix`, checked by signature and hash) the first time and
//! from the cache after that; and npm's cache made from a lockfile
//! ([`npm`]).
//!
//! ```ignore
//! let downloads = purebin_fetch::download::Downloads::new(k, purebin_host::cache::open(purebin_host::host_cache!()), purebin_net::Net::new(), purebin_posix::host_entropy!());
//! let node = purebin_node::Node::v26(downloads);
//! let p = node.program(k, &["node", "-e", "..."]);       // gets bin/node
//! let root = purebin_posix::fs::Ram::new();
//! let files = purebin_posix::fs::Files::new(fds, root);
//! node.mount(root, files);                               // the store, /proc/self/exe
//! files.mount("/usr/lib/node_modules/npm", node.npm());  // npm's files
//! ```
//!
//! All three come from one nixpkgs evaluation (Hydra eval 1831804 of
//! `nixpkgs:unstable`), so they share glibc and most libraries. Another
//! version is two more store paths (a [`Version`]).
//!
//! The binary names its loader and libraries (glibc, libstdc++, ICU,
//! OpenSSL, ...) by store path: the store mounted at `/nix/store` is all
//! it needs.

#![no_std]

extern crate alloc;

pub mod npm;

use purebin::{Kernel, Program};
use purebin_posix::fs::{FileSystem, Files, Ram};

/// A Node version: its store paths in nixpkgs.
pub struct Version {
    /// The Node store path (`bin/node`).
    pub node: &'static str,
    /// Its npm output (`lib/node_modules/npm`).
    pub npm: &'static str,
}

/// nixpkgs' nodejs-slim_22 (22.23.5) for aarch64-linux (Hydra build 353156008).
pub const V22: Version = Version {
    node: "/nix/store/x2sfh79n6md7p73lqk45wwjrbfy96g5c-nodejs-slim-22.23.5",
    npm: "/nix/store/0viqxbdwcc3qzzdhv8h8cjrvs1p0qndh-nodejs-slim-22.23.5-npm",
};

/// nixpkgs' nodejs-slim_24 (24.22.2) for aarch64-linux (Hydra build 352428229).
pub const V24: Version = Version {
    node: "/nix/store/ycwb9dbr67z9y7wdzm73bgjs4gsq8kb6-nodejs-slim-24.22.2",
    npm: "/nix/store/mzmsjj454wk6pgc9slwdz9hqxjmavbcq-nodejs-slim-24.22.2-npm",
};

/// nixpkgs' nodejs-slim_26 (26.13.1) for aarch64-linux (Hydra build 353156010).
pub const V26: Version = Version {
    node: "/nix/store/xcc70nr4632jyd3wmhl5rh7jfq2lfmmk-nodejs-slim-26.13.1",
    npm: "/nix/store/qpn3y9jwcdjz6mvvha52nz7z0927q6gi-nodejs-slim-26.13.1-npm",
};

/// Node and npm from the store (see the [crate docs](crate)).
pub struct Node {
    version: &'static Version,
    downloads: &'static purebin_fetch::download::Downloads,
    nix: &'static purebin_fetch::nix::Nix,
    node: &'static purebin_fetch::nix::Closure,
    npm: &'static purebin_fetch::nix::Closure,
}

impl Node {
    /// Node 22 ([`V22`]): see [`download`](Self::download).
    pub fn v22(downloads: &'static purebin_fetch::download::Downloads) -> Node {
        Self::download(downloads, &V22)
    }

    /// Node 24 ([`V24`]): see [`download`](Self::download).
    pub fn v24(downloads: &'static purebin_fetch::download::Downloads) -> Node {
        Self::download(downloads, &V24)
    }

    /// Node 26 ([`V26`]): see [`download`](Self::download).
    pub fn v26(downloads: &'static purebin_fetch::download::Downloads) -> Node {
        Self::download(downloads, &V26)
    }

    /// `version`'s Node and npm store paths from `downloads`, which may
    /// then reach cache.nixos.org.
    pub fn download(downloads: &'static purebin_fetch::download::Downloads, version: &'static Version) -> Node {
        downloads.allow(purebin_net::outbound!("cache.nixos.org", 443));
        let nix = purebin_fetch::nix::Nix::new(downloads);
        Node { version, downloads, nix, node: nix.closure(version.node), npm: nix.closure(version.npm) }
    }

    /// A program running Node with `argv` (it starts once Node and npm
    /// are there).
    pub fn program(&self, k: &mut Kernel, argv: &'static [&'static str]) -> &'static Program {
        let p = k.program_later(argv);
        self.node.binary_for(p, "bin/node");
        p.start_after(self.node).start_after(self.npm);
        p
    }

    /// The store: mount it at `/nix/store` (or use [`mount`](Self::mount)).
    pub fn store(&self) -> &'static dyn FileSystem {
        self.nix.store()
    }

    /// Where the binary is, by full path (`/proc/self/exe` links there:
    /// Node asks for its own path, `process.execPath`).
    pub fn exe(&self) -> &'static str {
        purebin::leak_str(alloc::format!("{}/bin/node", self.version.node).as_bytes())
    }

    /// What every Node program's files need: the store at `/nix/store`
    /// (Node, its loader and libraries, by full path) and `/proc/self/exe`
    /// in `root`.
    pub fn mount(&self, root: &'static Ram, files: &'static Files) {
        root.symlink("/proc/self/exe", self.exe());
        files.mount("/nix/store", self.store());
    }

    /// npm's files (`lib/node_modules/npm`), read-only.
    pub fn npm(&self) -> &'static dyn FileSystem {
        self.npm.tree("lib/node_modules/npm")
    }

    /// The packages the lockfile at `path` in `fs` pins, as npm's cache
    /// (`--cache`, with `--offline`), from registry.npmjs.org (the same
    /// downloads, which may then reach it). Programs that use it:
    /// `p.start_after(packages)`.
    pub fn npm_packages(&self, fs: &'static dyn FileSystem, path: &'static str) -> &'static npm::NpmCache {
        self.downloads.allow(purebin_net::outbound!("registry.npmjs.org", 443));
        npm::NpmCache::new(self.downloads, fs, path)
    }
}
