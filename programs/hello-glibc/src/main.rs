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
    // Files: glibc from the Nix store (its closure at /nix/store, where
    // its loader looks for the libraries), and its lib/ at /lib, where the
    // program's PT_INTERP names the loader. Inputs of a tool's run: it
    // executes once they're here.
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new());
    let glibc = downloads.nix().closure(GLIBC);
    let tool = sys::run::Tool::new(k, "hello-glibc", purebin::include_aligned!("../bin/hello-glibc"), &["/nix/store", "/lib"], move |p, fds, files| {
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
    });
    tool.env(&["GREETING=hi there"]);
    let run = tool.run(&["./hello-glibc", "one", "two words"], &[glibc.store().into(), glibc.tree("lib").into()]);
    k.exit_code(purebin::evaluate(run));
}
