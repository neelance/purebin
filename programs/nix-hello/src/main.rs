//! Kernel for nixpkgs' `hello` (GNU hello 2.12.3, aarch64-linux, glibc),
//! fetched from cache.nixos.org with its closure (`purebin_fetch::nix`).
//! One store path is pinned here; every narinfo's signature and every
//! NAR's hash is checked, and everything is cached. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use core::str;

use purebin_fetch::download::Downloads;
use purebin_machine::{Failure, Kernel, println};
use purebin_net::Net;
use purebin_posix::{fs, random};
use purebin_run::Tool;

purebin_machine::entry!(setup);

/// From Hydra evaluation 1832688 of `nixpkgs:unstable`.
const HELLO: &str = purebin_fetch::pin!(aarch64: "/nix/store/cwn3i5s0ad1p1rn9ydg1wd3ql0rm2lri-hello-2.12.3", x86_64: "/nix/store/dcg4mi1h810kl0q5skk995b8nb2idg1g-hello-2.12.3");

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    let downloads = Downloads::new(k, cache, net);
    let nix = downloads.nix();
    let hello = nix.closure(HELLO);

    // Its closure at /nix/store, where its loader (PT_INTERP) and glibc
    // are by full path, is an input, so it executes once the store is here.
    let tool = Tool::new(
        k,
        hello.file("bin/hello"),
        |p, fds, files| {
            fs::glibc(p, fds, files);
            purebin_machine::syscalls!(p, {
                PREAD64         => fds.pread64(),
                GETRANDOM       => random::getrandom,
            });
        },
    );
    let store = hello.store();
    let run = tool
        .mount_read_only("/nix/store", store)
        .run(&["--greeting=Hello from the Nix store!"]);
    // The run's status; once known, what its /nix/store held: only hello's
    // closure, not the fetcher's curl, which the same downloads' store has
    // too.
    async move {
        purebin_run::wait(run).await?;
        // Sorted without their hashes, which differ between pins and
        // architectures.
        let mut names: Vec<_> = fs::entries(&store.tree().view())
            .expect("the store is here")
            .into_iter()
            .map(|(path, _)| path)
            .filter(|path| !path.contains(&b'/'))
            .map(|name| name[33..].to_vec())
            .collect();
        names.sort();
        for name in names {
            println!("/nix/store/{}", str::from_utf8(&name).unwrap_or("?"));
        }
        Ok(())
    }
}
