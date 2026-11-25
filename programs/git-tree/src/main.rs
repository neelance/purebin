//! Kernel for `sys::git`: the tree of a git repository at a revision given
//! when the kernel starts (`cargo xtask run git-tree rev=master`; default:
//! a pinned commit), cloned by git (shallow) or taken from the cache by
//! commit. Prints the commit and the tree. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, Subsystem, println, sys};

purebin::entry!(setup);

const URL: &str = "https://github.com/octocat/Hello-World";

fn setup(k: &mut Kernel) {
    // The revision is an argument, not part of the kernel: every commit
    // shares this kernel's cached actions.
    let rev = purebin::kernel_arg!("rev").unwrap_or("7fd1a60b01f91b314f59955a4e4d4e80d8edf11d");
    let cache = sys::cache::open(purebin::host_cache!());
    // git comes from the Nix binary cache, when a checkout needs it.
    let net = sys::net::Net::new();
    let downloads = sys::download::Downloads::new(k, cache, net, purebin::host_entropy!());
    downloads.allow(purebin::outbound!("cache.nixos.org", 443));
    let git = sys::git::Git::new(k, sys::nix::Nix::new(downloads), net, purebin::host_entropy!());
    git.allow(purebin::outbound!("github.com", 443));
    let src = git.checkout(URL, rev);
    let show: &'static Show = alloc::boxed::Box::leak(alloc::boxed::Box::new(Show { src }));
    purebin::register_subsystem(show);
}

/// Prints the checkout once it's there, then ends the kernel.
struct Show {
    src: &'static sys::git::Checkout,
}

impl Subsystem for Show {
    fn idle(&self) -> bool {
        if self.src.failed() {
            println!("{URL}: the checkout failed");
            purebin::exit(1);
        }
        if !self.src.done() {
            return false;
        }
        println!("{URL} at {}", self.src.commit().unwrap_or_default());
        let tree = self.src.tree();
        for path in sys::map::files(tree) {
            let node = tree.lookup(&path.as_bytes()[1..]).unwrap();
            println!("  {path} ({} bytes)", tree.stat(node).size);
            for line in core::str::from_utf8(tree.contents(node).unwrap_or(b"")).unwrap_or("?").lines() {
                println!("    {line}");
            }
        }
        purebin::exit(0);
    }
}
