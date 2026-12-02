//! Kernel for `cpp-threads`: a dynamically linked C++ program (glibc,
//! libc++ linked in) using std::thread, mutexes, condition variables,
//! exceptions across threads and thread_local. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

/// nixpkgs' glibc, from Hydra's `nixpkgs:unstable:glibc.aarch64-linux`
/// (build 354492199): its loader and libraries.
const GLIBC: &str = "/nix/store/kv7zvami754wva4ddszyy5p5dnzxa9jd-glibc-2.44-57";

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {

    // Files: glibc from the Nix store (its closure at /nix/store, where
    // its loader looks for the libraries), and its lib/ at /lib, where the
    // program's PT_INTERP names the loader. Inputs of a tool's run: it
    // executes once they're here.
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new());
    let glibc = downloads.nix().closure(GLIBC);
    let tool = purebin_posix::run::Tool::new(k, "cpp-threads", purebin_machine::include_aligned!("../bin/cpp-threads"), &["/nix/store", "/lib"], move |p, fds, files| {
        // The dynamic loader: open, read and map each library.
        purebin_machine::syscalls!(p, {
            BRK             => purebin_posix::mem::brk,
            MMAP            => fds.mmap(), // anonymous memory and file mappings
            OPENAT          => files.openat(),
            READ            => fds.read(),
            FSTAT           => fds.fstat(),
            CLOSE           => fds.close(),
            FACCESSAT       => files.faccessat(),
            NEWFSTATAT      => files.newfstatat(), // the loader's search directories
            // Shortcut: all pages stay read/write/execute (also guard pages).
            MPROTECT        => purebin_posix::ignore,
            MUNMAP          => purebin_posix::mem::munmap,

            // glibc's startup.
            SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
            SET_ROBUST_LIST => purebin_posix::thread::set_robust_list,
            RSEQ            => purebin_posix::thread::rseq_unavailable,
            PRLIMIT64       => purebin_posix::process::prlimit64,
            GETRANDOM       => purebin_posix::random::getrandom_deterministic,

            // Threads: glibc's pthread_create (clone3, with a signal handler for
            // cancellation and all signals blocked around it), libc++'s static
            // guard and mutex/condition variable (futexes), thread exit.
            CLONE3          => purebin_posix::thread::clone3,
            FUTEX           => purebin_posix::thread::futex,
            EXIT            => purebin_posix::thread::exit_thread,
            GETTID          => purebin_posix::thread::gettid,
            RT_SIGACTION    => purebin_posix::signal::rt_sigaction_ignore,
            RT_SIGPROCMASK  => purebin_posix::signal::rt_sigprocmask_ignore,
            // glibc installs each thread stack's guard page with
            // madvise(MADV_GUARD_INSTALL = 0x66): not enforced (shortcut: as with
            // mprotect, all pages are accessible); MADV_DONTNEED frees pages.
            MADVISE         => purebin_posix::mem::madvise,

            WRITE           => fds.write(),
            EXIT_GROUP      => purebin_posix::process::exit,
        });
    });
    let run = tool.run(&["cpp-threads"], &[glibc.store().into(), glibc.tree("lib").into()]);
    k.exit_code(purebin_posix::evaluate(run));
}
