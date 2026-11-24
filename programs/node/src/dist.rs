//! Node.js's official build for Linux on arm64, downloaded from nodejs.org
//! (pinned by its SHA-256) the first time and from the cache after that.
//! Shared by the Node kernels (`#[path]`): `node`, `npm`, `npm-install`,
//! `devserver`, `devserver-host`.
//!
//! ```ignore
//! let downloads = sys::download::Downloads::new(k, sys::cache::open(purebin::host_cache!()), sys::net::Net::new(), purebin::host_entropy!());
//! let node = dist::Node::download(downloads);
//! let p = node.program(k, &["node", "-e", "..."]);       // gets bin/node
//! files.mount("/usr/lib/node_modules/npm", node.npm());  // lib/node_modules/npm
//! ```
//!
//! The libraries Node needs from a Linux system (glibc's loader, libstdc++,
//! ...) stay embedded, from `programs/node/bin/lib` (see its NOTES.md).

use purebin::{Kernel, Program, sys};

pub const URL: &str = "https://nodejs.org/dist/v26.13.1/node-v26.13.1-linux-arm64.tar.gz";
/// From nodejs.org's SHASUMS256.txt for v26.13.1.
pub const SHA256: &str = "80a330b35415382878df18d41afbd106ea89bfb3be0087d6608e289a14c5cc7d";

/// Node's download (see the [module docs](self)).
pub struct Node {
    downloads: &'static sys::download::Downloads,
    archive: &'static sys::download::Archive,
}

impl Node {
    /// Node's archive from `downloads`, which may then reach nodejs.org.
    pub fn download(downloads: &'static sys::download::Downloads) -> Node {
        downloads.allow(purebin::outbound!("nodejs.org", 443));
        Node { downloads, archive: downloads.archive(URL, SHA256) }
    }

    /// A program running Node with `argv` (it starts once Node is there).
    pub fn program(&self, k: &mut Kernel, argv: &'static [&'static str]) -> &'static Program {
        let p = k.program_later(argv);
        self.archive.binary_for(p, "node-v26.13.1-linux-arm64/bin/node");
        p
    }

    /// npm's files (`lib/node_modules/npm`), read-only.
    #[allow(dead_code)] // not every kernel runs npm
    pub fn npm(&self) -> &'static dyn sys::fs::FileSystem {
        self.archive.tree("node-v26.13.1-linux-arm64/lib/node_modules/npm")
    }

    /// The packages the lockfile at `path` in `fs` pins, as npm's cache
    /// (`--cache`, with `--offline`), from registry.npmjs.org (the same
    /// downloads, which may then reach it). Programs that use it:
    /// `p.start_after(packages)`.
    #[allow(dead_code)] // not every kernel runs npm
    pub fn npm_packages(&self, fs: &'static dyn sys::fs::FileSystem, path: &'static str) -> &'static sys::npm::NpmCache {
        self.downloads.allow(purebin::outbound!("registry.npmjs.org", 443));
        sys::npm::NpmCache::new(self.downloads, fs, path)
    }
}
