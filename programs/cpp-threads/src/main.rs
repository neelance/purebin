//! Kernel for `cpp-threads`: a dynamically linked C++ program (glibc,
//! libc++ linked in) using std::thread, mutexes, condition variables,
//! exceptions across threads and thread_local. See NOTES.md.

#![no_std]
#![no_main]

use purebin_fetch::download::Downloads;
use purebin_machine::Kernel;
use purebin_net::Net;
use purebin_posix::fs::Tree;
use purebin_posix::{fs, mem, random, signal, thread};
use purebin_run::Tool;

/// nixpkgs' glibc, from Hydra's `nixpkgs:unstable:glibc.aarch64-linux`
/// (build 354492199): its loader and libraries.
const GLIBC: &str = "/nix/store/kv7zvami754wva4ddszyy5p5dnzxa9jd-glibc-2.44-57";

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    // glibc from the Nix store: its closure at /nix/store, where its loader
    // looks for the libraries, and its lib/ at /lib, where the program's
    // PT_INTERP names the loader. The run executes once these inputs are
    // here.
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    let downloads = Downloads::new(k, cache, net);
    let glibc = downloads.nix().closure(GLIBC);
    let tool = Tool::new(
        k,
        "/bin/cpp-threads",
        &["/nix/store", "/lib"],
        move |p, fds, files| {
            // The dynamic loader: open, read and map each library.
            fs::glibc(p, fds, files);
            purebin_machine::syscalls!(p, {
                // glibc's startup.
                GETRANDOM       => random::getrandom_deterministic,

                // Threads: glibc's pthread_create (clone3, with a signal handler
                // for cancellation and all signals blocked around it), libc++'s
                // static guard and mutex/condition variable (futexes), thread exit.
                CLONE3          => thread::clone3,
                FUTEX           => thread::futex,
                EXIT            => thread::exit_thread,
                GETTID          => thread::gettid,
                RT_SIGACTION    => signal::rt_sigaction_ignore,
                RT_SIGPROCMASK  => signal::rt_sigprocmask_ignore,
                // glibc installs each thread stack's guard page with
                // madvise(MADV_GUARD_INSTALL = 0x66). Shortcut: it isn't
                // enforced; as with mprotect, all pages are accessible.
                // MADV_DONTNEED frees pages.
                MADVISE         => mem::madvise,
            });
        },
    )
    .files(
        "/bin",
        Tree::empty().file(
            "/cpp-threads",
            purebin_machine::include_aligned!("../bin/cpp-threads"),
        ),
    );
    let run = tool.run(&[], &[glibc.store().into(), glibc.tree("lib").into()]);
    k.exit_code(purebin_run::evaluate(run));
}
