//! Kernel for nixpkgs' `hello` (GNU hello 2.12.3, aarch64-linux, glibc),
//! fetched from cache.nixos.org with its closure (`purebin_fetch::nix`): one store
//! path pinned here; every narinfo's signature and every NAR's hash is
//! checked, and everything is cached. See NOTES.md.

#![no_std]
#![no_main]

use purebin::Kernel;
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
    p.start_after(hello);

    // The store, where its loader (PT_INTERP) and glibc are, by full path.
    let root = sys::fs::Ram::new();
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, root);
    files.mount("/nix/store", nix.store());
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
}
