//! Kernel for nixpkgs' `hello` (GNU hello 2.12.3, aarch64-linux, glibc),
//! fetched from cache.nixos.org with its closure (`purebin_fetch::nix`): one store
//! path pinned here; every narinfo's signature and every NAR's hash is
//! checked, and everything is cached. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use core::cell::Cell;

use purebin::{Kernel, println};
use purebin_posix as sys;

purebin::entry!(setup);

/// From Hydra's `nixpkgs:unstable:hello.aarch64-linux` (build 352400439).
const HELLO: &str = "/nix/store/hwrycgha80xa6n743pfqa3s1wn4bakx7-hello-2.12.3";

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new(), purebin_posix::host_entropy!());
    downloads.allow(purebin_net::outbound!("cache.nixos.org", 443));
    let nix = purebin_fetch::nix::Nix::new(downloads);
    let hello = nix.closure(HELLO);

    let p = k.program_at(hello.file("bin/hello"), &["hello", "--greeting=Hello from the Nix store!"]);

    // Its closure at /nix/store, where its loader (PT_INTERP) and glibc
    // are, by full path: a value, so p starts once it's here.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, root);
    let store = hello.store();
    files.mount("/nix/store", store);
    purebin::syscalls!(p, {
        BRK             => sys::mem::brk,
        MMAP            => fds.mmap(),
        MUNMAP          => sys::mem::munmap,
        MPROTECT        => sys::ignore,
        OPENAT          => files.openat(),
        NEWFSTATAT      => files.newfstatat(),
        FACCESSAT       => files.faccessat(),
        READ            => fds.read(),
        PREAD64         => fds.pread64(),
        FSTAT           => fds.fstat(),
        CLOSE           => fds.close(),
        SET_TID_ADDRESS => sys::process::set_tid_address,
        SET_ROBUST_LIST => sys::thread::set_robust_list,
        RSEQ            => sys::thread::rseq_unavailable,
        PRLIMIT64       => sys::process::prlimit64,
        GETRANDOM       => sys::random::getrandom_deterministic,
        IOCTL           => sys::console::ioctl_not_a_tty,
        WRITE           => fds.write(),
        EXIT_GROUP      => sys::process::exit,
    });
    k.exit_code(p);
    // Once it ran: what its /nix/store held (only hello's closure, not the
    // fetcher's curl, which the same downloads' store has too).
    let reported = Cell::new(false);
    k.when_settled(move || {
        if p.ended().is_some() && !reported.replace(true) {
            let names: Vec<_> = sys::fs::walk(store.tree().mount(), b"").into_iter().map(|(path, _)| path).filter(|path| !path.contains(&b'/')).collect();
            for name in names {
                println!("/nix/store/{}", core::str::from_utf8(&name[33..]).unwrap_or("?"));
            }
        }
        false
    });
}
