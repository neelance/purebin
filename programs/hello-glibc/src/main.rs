//! Kernel for `hello-glibc`: a dynamically linked C program. The kernel
//! loads glibc's dynamic loader (named in the program's `PT_INTERP`), which
//! loads the shared libraries from the in-memory files. See NOTES.md.

#![no_std]
#![no_main]

use purebin::Kernel;
use purebin_posix as sys;

/// nixpkgs' glibc, from Hydra's `nixpkgs:unstable:glibc.aarch64-linux`
/// (build 354492199): its loader and libraries.
const GLIBC: &str = "/nix/store/kv7zvami754wva4ddszyy5p5dnzxa9jd-glibc-2.44-57";

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/hello-glibc"), &["./hello-glibc", "one", "two words"]);
    p.env(&["GREETING=hi there"]);

    // Files: glibc from the Nix store (its closure at /nix/store, where
    // its loader looks for the libraries), and its lib/ at /lib, where the
    // program's PT_INTERP names the loader. Values: p starts once they're
    // here.
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new());
    let glibc = downloads.nix().closure(GLIBC);
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, sys::fs::Tree::empty());
    files.mount("/nix/store", glibc.store());
    files.mount("/lib", glibc.tree("lib"));

    // The dynamic loader: open, read and map each library.
    purebin::syscalls!(p, {
        BRK             => sys::mem::brk,
        MMAP            => fds.mmap(), // anonymous memory and file mappings
        OPENAT          => files.openat(),
        READ            => fds.read(),
        FSTAT           => fds.fstat(),
        CLOSE           => fds.close(),
        FACCESSAT       => files.faccessat(),
        NEWFSTATAT      => files.newfstatat(), // the loader's search directories
        // Shortcut: all pages stay read/write/execute.
        MPROTECT        => sys::ignore,
        MUNMAP          => sys::mem::munmap,

        // glibc's startup.
        SET_TID_ADDRESS => sys::process::set_tid_address,
        SET_ROBUST_LIST => sys::thread::set_robust_list,
        RSEQ            => sys::thread::rseq_unavailable,
        PRLIMIT64       => sys::process::prlimit64,
        GETRANDOM       => sys::random::getrandom_deterministic,

        WRITE           => fds.write(),
        EXIT_GROUP      => sys::process::exit,
    });
    k.exit_code(p);
}
