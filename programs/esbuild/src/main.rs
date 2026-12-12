//! Kernel for nixpkgs' `esbuild` (v0.27.2, Go, from the Nix store),
//! bundling a small TypeScript project from `files/` into `/out/bundle.js`
//! and `/out/meta.json`. See NOTES.md for the shortcuts taken.

#![no_std]
#![no_main]

use purebin_fetch::download::Downloads;
use purebin_machine::Kernel;
use purebin_net::Net;
use purebin_posix::fs::{Tree, Var};
use purebin_posix::poll::Poll;
use purebin_posix::{fs, mem, process, random, signal, thread, time};
use purebin_run::Tool;

/// nixpkgs' esbuild, from Hydra evaluation 1832688 of `nixpkgs:unstable`.
const ESBUILD: &str = purebin_fetch::pin!(aarch64: "/nix/store/4hb2gd628bhwjnl9ch773ajmxp5pq155-esbuild-0.27.2", x86_64: "/nix/store/rr6xh6myrsmg3lbhnwypdjs6mag0wb79-esbuild-0.27.2");

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    let downloads = Downloads::new(k, cache, net);
    let esbuild = downloads.nix().closure(ESBUILD);
    // The project to bundle, at the same paths under `/`: the tool's root,
    // which it writes over in its layer. Its closure is an input at
    // /nix/store.
    let root = Tree::empty()
        .file("/src/main.ts", include_bytes!("../files/src/main.ts"))
        .file(
            "/src/components/index.ts",
            include_bytes!("../files/src/components/index.ts"),
        )
        .file(
            "/src/components/shout.ts",
            include_bytes!("../files/src/components/shout.ts"),
        )
        .file(
            "/src/data/config.json",
            include_bytes!("../files/src/data/config.json"),
        )
        .file(
            "/node_modules/tiny-format/package.json",
            include_bytes!("../files/node_modules/tiny-format/package.json"),
        )
        .file(
            "/node_modules/tiny-format/lib/index.js",
            include_bytes!("../files/node_modules/tiny-format/lib/index.js"),
        );
    let tool = Tool::new(
        k,
        esbuild.file("bin/esbuild"),
        &["/nix/store"],
        move |p, fds, files| {
            let poll = Poll::new(fds);
            // nixpkgs builds esbuild with cgo, so it's linked against glibc:
            // glibc's loader maps the libraries from the store.
            fs::glibc(p, fds, files);
            purebin_machine::syscalls!(p, {
                GETRANDOM       => random::getrandom,
                // Go runtime startup: CPU count (GOMAXPROCS = 1), std fd checks
                // (F_GETFL), rlimit for os.
                FCNTL           => fds.fcntl(),
                // mmap and munmap come with `fs::glibc`; madvise only returns
                // memory to the OS.
                MADVISE         => mem::madvise, // Go's scavenger: MADV_DONTNEED
                // Signals: Go installs handlers for every signal; none is ever delivered.
                RT_SIGACTION    => signal::rt_sigaction_ignore,
                RT_SIGPROCMASK  => signal::rt_sigprocmask_ignore,
                SIGALTSTACK     => signal::sigaltstack_ignore,

                // Threads (sysmon and spare Ms), futexes, the network poller. Go
                // registers every opened fd with epoll; files and directories get
                // EPERM, as on Linux.
                CLONE3          => thread::clone3, // glibc's pthread_create (cgo)
                GETTID          => thread::gettid,
                FUTEX           => thread::futex,
                NANOSLEEP       => thread::nanosleep,
                CLOCK_GETTIME   => time::clock_gettime,
                // Not called in a normal run; Go uses them under contention / to preempt.
                SCHED_YIELD     => thread::sched_yield,
                TGKILL          => thread::tgkill_drop_sigurg,
                GETPID          => process::getpid,
                EXIT            => thread::exit_thread,
                EVENTFD2        => poll.eventfd2(),

                // Files and directories. esbuild resolves imports by listing directories
                // (os.Open + getdents64) and lstat-ing entries, reads files with
                // os.ReadFile, and writes out/ with os.MkdirAll + os.WriteFile.
                GETCWD          => fs::getcwd, // "/": relative paths start there
                GETDENTS64      => fds.getdents64(),
                MKDIRAT         => files.mkdirat(),
            });
            poll.register_epoll(p); // epoll_create1, epoll_ctl, epoll_pwait
        },
    );
    tool.root(root);
    let run = tool.run(
        &[
            "src/main.ts",
            "--bundle",
            "--format=esm",
            "--outfile=out/bundle.js",
            "--metafile=out/meta.json",
            "--log-level=warning",
        ],
        &[esbuild.store().into()],
    );
    // Its status; once known, the bundle and its metafile are sent to the
    // host.
    purebin_run::task(async move {
        let status = purebin_run::wait(run).await;
        let out = Var::tree(run.output());
        fs::export_from(&out, "/out/bundle.js");
        fs::export_from(&out, "/out/meta.json");
        status
    })
}
