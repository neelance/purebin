//! Kernel for `purebin_git`: the tree of a git repository at a revision given
//! when the kernel starts (`cargo xtask run git-tree rev=master`; default:
//! a pinned commit), cloned by git (shallow) or taken from the cache by
//! commit. Prints the commit and the tree. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, Next, println};

purebin::entry!(setup);

const URL: &str = "https://github.com/octocat/Hello-World";

fn setup(k: &mut Kernel) {
    // The revision is an argument, not part of the kernel. It reaches
    // cached actions only through the checkout's tree, a tracked input
    // whose reads are in their keys: `tracked`, so every commit shares this
    // kernel's cached actions.
    let rev = purebin::kernel_arg!("rev", tracked).unwrap_or("7fd1a60b01f91b314f59955a4e4d4e80d8edf11d");
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    // git comes from the Nix binary cache, when a checkout needs it.
    let net = purebin_net::Net::new();
    let downloads = purebin_fetch::download::Downloads::new(k, cache, net, purebin_posix::host_entropy!());
    downloads.allow(purebin_net::outbound!("cache.nixos.org", 443));
    let git = purebin_git::Git::new(k, purebin_fetch::nix::Nix::new(downloads), net, purebin_posix::host_entropy!());
    git.allow(purebin_net::outbound!("github.com", 443));
    let src = git.checkout(URL, rev);
    k.exit_code(src); // the output; the driver reads its tree
    let show: &'static Show = alloc::boxed::Box::leak(alloc::boxed::Box::new(Show { src }));
    k.when_exit_code(move |_| show.next());
}

/// Prints the checkout once it's there, then ends the kernel.
struct Show {
    src: &'static purebin_git::Checkout,
}

impl Show {
    /// The step settled: report, then edit the input or end.
    fn next(&self) -> Next {
        if self.src.failed() {
            println!("{URL}: the checkout failed");
            return Next::Exit; // its code: 1
        }
        println!("{URL} at {}", self.src.commit().unwrap_or_default());
        let tree = purebin_posix::fs::Var::tree(self.src).mount();
        for path in purebin_map::files(tree) {
            let node = tree.lookup(&path.as_bytes()[1..]).unwrap();
            println!("  {path} ({} bytes)", tree.stat(node).size);
            for line in core::str::from_utf8(tree.contents(node).unwrap_or(b"")).unwrap_or("?").lines() {
                println!("    {line}");
            }
        }
        Next::Exit
    }
}
