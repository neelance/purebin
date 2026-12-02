//! Kernel for nixpkgs' `hello` (GNU hello 2.12.3, aarch64-linux, glibc),
//! fetched from cache.nixos.org with its closure (`purebin_fetch::nix`): one store
//! path pinned here; every narinfo's signature and every NAR's hash is
//! checked, and everything is cached. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;

use purebin_machine::{Kernel, println};
use purebin_posix::run::Tool;

purebin_machine::entry!(setup);

/// From Hydra's `nixpkgs:unstable:hello.aarch64-linux` (build 352400439).
const HELLO: &str = "/nix/store/hwrycgha80xa6n743pfqa3s1wn4bakx7-hello-2.12.3";

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new());
    let nix = downloads.nix();
    let hello = nix.closure(HELLO);

    // A tool's run: its closure at /nix/store, where its loader
    // (PT_INTERP) and glibc are, by full path, is an input, so it
    // executes once the store is here.
    let tool = Tool::at(k, "hello", hello.file("bin/hello"), &["/nix/store"], |p, fds, files| {
        purebin_machine::syscalls!(p, {
            BRK             => purebin_posix::mem::brk,
            MMAP            => fds.mmap(),
            MUNMAP          => purebin_posix::mem::munmap,
            MPROTECT        => purebin_posix::ignore,
            OPENAT          => files.openat(),
            NEWFSTATAT      => files.newfstatat(),
            FACCESSAT       => files.faccessat(),
            READ            => fds.read(),
            PREAD64         => fds.pread64(),
            FSTAT           => fds.fstat(),
            CLOSE           => fds.close(),
            SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
            SET_ROBUST_LIST => purebin_posix::thread::set_robust_list,
            RSEQ            => purebin_posix::thread::rseq_unavailable,
            PRLIMIT64       => purebin_posix::process::prlimit64,
            GETRANDOM       => purebin_posix::random::getrandom_deterministic,
            IOCTL           => purebin_posix::console::ioctl_not_a_tty,
            WRITE           => fds.write(),
            EXIT_GROUP      => purebin_posix::process::exit,
        });
    });
    let store = hello.store();
    let run = tool.run(&["hello", "--greeting=Hello from the Nix store!"], &[store.into()]);
    // The output: the run's status; once known, what its /nix/store held (only
    // hello's closure, not the fetcher's curl, which the same downloads'
    // store has too).
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(run)], move |_, _| {
        let names: Vec<_> = purebin_posix::fs::walk(&store.tree().view(), b"").into_iter().map(|(path, _)| path).filter(|path| !path.contains(&b'/')).collect();
        for name in names {
            println!("/nix/store/{}", core::str::from_utf8(&name[33..]).unwrap_or("?"));
        }
    }));
}
