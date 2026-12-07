//! Kernel for `hello-glibc`: a dynamically linked C program. The kernel
//! loads glibc's dynamic loader (named in the program's `PT_INTERP`), which
//! loads the shared libraries from the in-memory files. See NOTES.md.

#![no_std]
#![no_main]

use purebin_fetch::download::Downloads;
use purebin_machine::{Kernel, Process};
use purebin_net::Net;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::spawn::Processes;
use purebin_posix::{fs, random, signal, thread};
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
    let procs = Processes::new();
    let tool = Tool::new(
        k,
        "/bin/hello-glibc",
        &["/nix/store", "/lib"],
        move |p, fds, files| {
            procs.started(p, fds, files);
            syscalls(p, fds, files, procs);
        },
    )
    .files(
        "/bin",
        Tree::empty().file(
            "/hello-glibc",
            purebin_machine::include_aligned!("../bin/hello-glibc"),
        ),
    );
    procs.adopt(tool.program(), move |p, fds, files| {
        syscalls(p, fds, files, procs)
    }); // its forked child
    tool.env(&["GREETING=hi there"]);
    let run = tool.run(
        &["one", "two words"],
        &[glibc.store().into(), glibc.tree("lib").into()],
    );
    k.exit_code(purebin_run::evaluate(run));
}

fn syscalls(
    p: &'static Process,
    fds: &'static Fds,
    files: &'static Files,
    procs: &'static Processes,
) {
    // The dynamic loader: open, read and map each library.
    fs::glibc(p, fds, files);
    purebin_machine::syscalls!(p, {
        // glibc's startup.
        GETRANDOM      => random::getrandom_deterministic,
        // A child, whose end runs the SIGCHLD handler.
        CLONE          => procs.clone(),
        WAIT4          => procs.wait4(),
        RT_SIGACTION   => signal::rt_sigaction,
        RT_SIGPROCMASK => signal::rt_sigprocmask_ignore,
        RT_SIGRETURN   => signal::rt_sigreturn,
        // The handler's backtrace loads libgcc_s, once (a futex wake).
        FUTEX          => thread::futex,
    });
}
