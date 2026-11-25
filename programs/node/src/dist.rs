//! Node.js 26.13.1 for Linux on arm64 from nixpkgs (`nodejs-slim_26` and
//! its npm), fetched from the Nix binary cache (`purebin_fetch::nix`, checked by
//! signature and hash) the first time and from the cache after that.
//! Shared by the Node kernels (`#[path]`): `node`, `npm`, `npm-install`,
//! `devserver`, `devserver-host`.
//!
//! ```ignore
//! let downloads = purebin_fetch::download::Downloads::new(k, purebin_host::cache::open(purebin_host::host_cache!()), purebin_net::Net::new(), purebin_posix::host_entropy!());
//! let node = dist::Node::download(downloads);
//! let p = node.program(k, &["node", "-e", "..."]);       // gets bin/node
//! files.mount("/nix/store", node.store());               // its loader and libraries
//! files.mount("/usr/lib/node_modules/npm", node.npm());  // npm's files
//! ```
//!
//! The binary names its loader and libraries (glibc, libstdc++, ICU,
//! OpenSSL, ...) by store path: the store mounted at `/nix/store` is all
//! it needs.

use purebin::{Kernel, Program};
use purebin_posix as sys;

/// nixpkgs' nodejs-slim_26 for aarch64-linux (Hydra build 353156010): `bin/node`.
pub const NODE: &str = "/nix/store/xcc70nr4632jyd3wmhl5rh7jfq2lfmmk-nodejs-slim-26.13.1";
/// Its npm output: `lib/node_modules/npm`.
pub const NPM: &str = "/nix/store/qpn3y9jwcdjz6mvvha52nz7z0927q6gi-nodejs-slim-26.13.1-npm";
/// Where the binary is (`/proc/self/exe`).
pub const EXE: &str = "/nix/store/xcc70nr4632jyd3wmhl5rh7jfq2lfmmk-nodejs-slim-26.13.1/bin/node";

/// Node and npm from the store (see the [module docs](self)).
pub struct Node {
    downloads: &'static purebin_fetch::download::Downloads,
    nix: &'static purebin_fetch::nix::Nix,
    node: &'static purebin_fetch::nix::Closure,
    npm: &'static purebin_fetch::nix::Closure,
}

impl Node {
    /// Node's and npm's store paths from `downloads`, which may then
    /// reach cache.nixos.org.
    pub fn download(downloads: &'static purebin_fetch::download::Downloads) -> Node {
        downloads.allow(purebin_net::outbound!("cache.nixos.org", 443));
        let nix = purebin_fetch::nix::Nix::new(downloads);
        Node { downloads, nix, node: nix.closure(NODE), npm: nix.closure(NPM) }
    }

    /// A program running Node with `argv` (it starts once Node and npm
    /// are there).
    pub fn program(&self, k: &mut Kernel, argv: &'static [&'static str]) -> &'static Program {
        let p = k.program_later(argv);
        self.node.binary_for(p, "bin/node");
        p.start_after(self.node).start_after(self.npm);
        p
    }

    /// The store: mount it at `/nix/store`.
    pub fn store(&self) -> &'static dyn sys::fs::FileSystem {
        self.nix.store()
    }

    /// npm's files (`lib/node_modules/npm`), read-only.
    #[allow(dead_code)] // not every kernel runs npm
    pub fn npm(&self) -> &'static dyn sys::fs::FileSystem {
        self.npm.tree("lib/node_modules/npm")
    }

    /// The packages the lockfile at `path` in `fs` pins, as npm's cache
    /// (`--cache`, with `--offline`), from registry.npmjs.org (the same
    /// downloads, which may then reach it). Programs that use it:
    /// `p.start_after(packages)`.
    #[allow(dead_code)] // not every kernel runs npm
    pub fn npm_packages(&self, fs: &'static dyn sys::fs::FileSystem, path: &'static str) -> &'static purebin_npm::NpmCache {
        self.downloads.allow(purebin_net::outbound!("registry.npmjs.org", 443));
        purebin_npm::NpmCache::new(self.downloads, fs, path)
    }
}
