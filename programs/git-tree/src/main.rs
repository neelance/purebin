//! Kernel for `purebin_git`: the tree of a git repository at a revision
//! given when the kernel starts (`cargo xtask run git-tree rev=master`; by
//! default a pinned commit), cloned by git (shallow) or taken from the
//! cache by commit. Prints the commit and the tree. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use core::str;

use purebin_fetch::download::Downloads;
use purebin_git::Git;
use purebin_machine::{Kernel, println};
use purebin_net::Net;
use purebin_posix::fs::Var;

purebin_machine::entry!(setup);

const URL: &str = "https://github.com/octocat/Hello-World";

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    // The revision is an argument, not part of the kernel. It reaches
    // cached runs only through the checkout's tree, a tracked input whose
    // reads are in their records. Hence `tracked`: every commit shares this
    // kernel's cached runs.
    let rev = purebin_machine::kernel_arg!("rev", tracked)
        .unwrap_or("7fd1a60b01f91b314f59955a4e4d4e80d8edf11d");
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    // git comes from the Nix binary cache, when a checkout needs it.
    let downloads = Downloads::new(k, cache, net);
    let git = Git::new(k, downloads.nix(), net);
    git.allow(purebin_net::outbound!("github.com", 443));
    // A commit as it is; a name (a branch, a tag) is resolved on the remote
    // as of the world (the boot time unless `world=` is given).
    let src = if purebin_git::is_commit(rev) {
        git.checkout(URL, rev)
    } else {
        git.checkout(URL, git.resolve(URL, rev, purebin_run::world()))
    };
    // The checkout's status (1 if it can't be had); once known, its tree.
    async move {
        let status = purebin_run::wait(src).await;
        if src.failed() {
            println!("{URL}: the checkout failed");
            return status;
        }
        println!("{URL} at {}", src.commit().unwrap_or_default());
        let tree = Var::tree(src);
        for path in tree.files() {
            let path = String::from_utf8_lossy(&path);
            let text = tree.read(&path);
            let text = text.as_deref().unwrap_or(b"");
            println!("  {path} ({} bytes)", text.len());
            for line in str::from_utf8(text).unwrap_or("?").lines() {
                println!("    {line}");
            }
        }
        status
    }
}
