//! Kernel for a cached action over a tree in the Nix store: the same
//! action reads npm's `package.json` with npm's tree at `/src`, from Node
//! 26 for one program and Node 24 for the other (as a version chosen by a
//! kernel argument would be, which isn't part of the kernel image). The
//! paths it reads are the same, so the action's cache key must hold which
//! store path the tree is: the second program must not be the first one's
//! cache hit. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, Node, println};
use purebin_fetch::nix::Nix;
use purebin_host::cache::Cache;
use purebin_posix::rerun::Action;
use purebin_posix as sys;
use sys::fs::{FileSystem, Files, Output, Publish, Ram};

purebin::entry!(setup);

/// The cached action "version": npm's version in `/src/package.json`,
/// with the tree of store path `npm` (its `lib/node_modules/npm`) at
/// `/src`.
fn version(k: &mut Kernel, cache: &'static Cache, nix: &'static Nix, name: &'static str, npm: &str) -> (&'static Action, &'static Output) {
    let closure = nix.closure(npm);
    let p = k.program(purebin::include_aligned!("../bin/lua"), &["lua", "/script.lua"]);
    p.named(name);
    let root = Ram::new();
    root.file("/script.lua", include_bytes!("../files/version.lua"));
    let fds = sys::fd::Fds::new(p);
    let files = Files::new(fds, root);
    files.mount("/src", closure.tree("lib/node_modules/npm"));
    let out = Output::new(Publish::Exit);
    files.output("/out", out);
    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        CLOCK_GETTIME     => sys::time::clock_gettime,
        MMAP              => sys::mem::mmap,
        MREMAP            => sys::mem::mremap_copy,
        MUNMAP            => sys::mem::munmap,
        OPENAT            => files.openat(),
        READ              => fds.read(),
        READV             => fds.readv(),
        WRITE             => fds.write(),
        WRITEV            => fds.writev(),
        LSEEK             => fds.lseek(),
        CLOSE             => fds.close(),
        RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,
        IOCTL             => sys::console::ioctl_not_a_tty,
        EXIT_GROUP        => sys::process::exit,
    });
    (cache.action("version", p, files, out), out)
}

/// npm of Node 26 and of Node 24 (`purebin_node`'s pins).
const NPM_26: &str = "/nix/store/qpn3y9jwcdjz6mvvha52nz7z0927q6gi-nodejs-slim-26.13.1-npm";
const NPM_24: &str = "/nix/store/mzmsjj454wk6pgc9slwdz9hqxjmavbcq-nodejs-slim-24.22.2-npm";

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new(), purebin_posix::host_entropy!());
    downloads.allow(purebin_net::outbound!("cache.nixos.org", 443));
    let nix = downloads.nix();
    let (a, _) = version(k, cache, nix, "a", NPM_26);
    let (b, b_out) = version(k, cache, nix, "b", NPM_24);
    // The driver reads both outputs (not a mount): it demands them.
    a.demand();
    b.demand();
    let report: &'static Report = alloc::boxed::Box::leak(alloc::boxed::Box::new(Report { a, b, b_out }));
    k.when_settled(move || report.settled()); // once nothing else has anything to do
}

/// Once both actions are done: what b's output says, and how each ran.
struct Report {
    a: &'static Action,
    b: &'static Action,
    b_out: &'static Output,
}

impl Report {
    /// Called when the kernel is settled ([`Kernel::when_settled`]): true if it did something.
    fn settled(&self) -> bool {
        if self.a.runs() + self.a.hits() == 0 || self.b.runs() + self.b.hits() == 0 || !self.b_out.current() {
            return false;
        }
        let text = self.b_out.lookup(b"result.txt").ok().and_then(|n| self.b_out.contents(n)).unwrap_or(b"(nothing)\n");
        println!("b's output: {}", core::str::from_utf8(text).unwrap_or("?").trim_end());
        println!("a: ran {}x, {} cache hits; b: ran {}x, {} cache hits", self.a.runs(), self.a.hits(), self.b.runs(), self.b.hits());
        purebin::exit(0);
    }
}
