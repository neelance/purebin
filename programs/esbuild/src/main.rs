//! Kernel for nixpkgs' `esbuild` (v0.27.2, Go, from the Nix store), bundling a small TypeScript project
//! from `files/` into `/out/bundle.js` and `/out/meta.json`. See NOTES.md for
//! the shortcuts taken.

#![no_std]
#![no_main]

use purebin::Kernel;
use purebin_posix as sys;
use purebin_posix::run::Tool;

/// nixpkgs' esbuild, from Hydra's `nixpkgs:unstable:esbuild.aarch64-linux`
/// (build 354486687).
const ESBUILD: &str = "/nix/store/4hb2gd628bhwjnl9ch773ajmxp5pq155-esbuild-0.27.2";

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new());
    let esbuild = downloads.nix().closure(ESBUILD);
    // A tool's run: files (the project to bundle, at the same paths under
    // `/`: its root, which it writes over in its layer; its closure,
    // glibc if it links it, at /nix/store: an input), file descriptors
    // (stdin, stdout, stderr, open files), the path syscalls over them,
    // and eventfd/epoll.
    let root = sys::fs::Tree::empty()
        .file("/src/main.ts", include_bytes!("../files/src/main.ts"))
        .file("/src/components/index.ts", include_bytes!("../files/src/components/index.ts"))
        .file("/src/components/shout.ts", include_bytes!("../files/src/components/shout.ts"))
        .file("/src/data/config.json", include_bytes!("../files/src/data/config.json"))
        .file("/node_modules/tiny-format/package.json", include_bytes!("../files/node_modules/tiny-format/package.json"))
        .file("/node_modules/tiny-format/lib/index.js", include_bytes!("../files/node_modules/tiny-format/lib/index.js"));
    let tool = Tool::at(k, "esbuild", esbuild.file("bin/esbuild"), &["/nix/store"], move |p, fds, files| {
        let poll = sys::poll::Poll::new(fds);
        // glibc's loader and start (nixpkgs builds esbuild with cgo: it's
        // linked against glibc): the libraries mapped from the store.
        purebin::syscalls!(p, {
            BRK               => sys::mem::brk,
            FACCESSAT         => files.faccessat(),
            SET_TID_ADDRESS   => sys::process::set_tid_address,
            SET_ROBUST_LIST   => sys::thread::set_robust_list,
            RSEQ              => sys::thread::rseq_unavailable,
            GETRANDOM         => sys::random::getrandom_deterministic,
            // Go runtime startup: CPU count (GOMAXPROCS = 1), std fd checks
            // (F_GETFL), rlimit for os.
            SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
            FCNTL             => fds.fcntl(),
            PRLIMIT64         => sys::process::prlimit64,
            // Memory: mmap (the libraries from files, Go's heap demand-zero; Go
            // unmaps after failed address hints; madvise only returns memory to
            // the OS); mprotect ignored (every page is accessible).
            MMAP              => fds.mmap(),
            MPROTECT          => sys::ignore,
            MUNMAP            => sys::mem::munmap,
            MADVISE           => sys::mem::madvise, // Go's scavenger: MADV_DONTNEED
            // Signals: Go installs handlers for every signal; none is ever delivered.
            RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
            RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,
            SIGALTSTACK       => sys::signal::sigaltstack_ignore,

            // Threads (sysmon and spare Ms), futexes, the network poller (Go
            // registers every opened fd with epoll; files and directories get EPERM,
            // as on Linux).
            CLONE3            => sys::thread::clone3, // glibc's pthread_create (cgo)
            GETTID            => sys::thread::gettid,
            FUTEX             => sys::thread::futex,
            NANOSLEEP         => sys::thread::nanosleep,
            CLOCK_GETTIME     => sys::time::clock_gettime,
            // Not called in a normal run; Go uses them under contention / to preempt.
            SCHED_YIELD       => sys::thread::sched_yield,
            TGKILL            => sys::thread::tgkill_drop_sigurg,
            GETPID            => sys::process::getpid,
            EXIT              => sys::thread::exit_thread,
            EVENTFD2          => poll.eventfd2(),

            // Files and directories. esbuild resolves imports by listing directories
            // (os.Open + getdents64) and lstat-ing entries, reads files with
            // os.ReadFile, and writes out/ with os.MkdirAll + os.WriteFile.
            OPENAT            => files.openat(),
            READ              => fds.read(),
            WRITE             => fds.write(),
            CLOSE             => fds.close(),
            FSTAT             => fds.fstat(),
            NEWFSTATAT        => files.newfstatat(),
            GETCWD            => sys::fs::getcwd, // "/": relative paths start there
            GETDENTS64        => fds.getdents64(),
            MKDIRAT           => files.mkdirat(),

            // esbuild checks whether stdin/stderr are terminals (colors, stdin input).
            IOCTL             => sys::console::ioctl_not_a_tty,
            EXIT_GROUP        => sys::process::exit,
        });
        poll.register_epoll(p); // epoll_create1, epoll_ctl, epoll_pwait
    });
    tool.root(root);
    let run = tool.run(
        &[
            "esbuild",
            "src/main.ts",
            "--bundle",
            "--format=esm",
            "--outfile=out/bundle.js",
            "--metafile=out/meta.json",
            "--log-level=warning",
        ],
        &[esbuild.store().into()],
    );
    // Its status; once known, the bundle and its metafile (its output),
    // sent to the host.
    k.exit_code(purebin::exit_code::phases(&[purebin::evaluate(run)], move |_, _| {
        let out = sys::fs::Var::tree(run.output());
        sys::fs::export_from(&out, "/out/bundle.js");
        sys::fs::export_from(&out, "/out/meta.json");
    }));
}
