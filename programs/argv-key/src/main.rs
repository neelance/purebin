//! Kernel for a cached action whose programs differ only in their
//! arguments: `a` and `b` are the action "echo" with argv `one` and `two`
//! and nothing else to read. Arguments are part of what the action does,
//! so `b` must run, not be `a`'s cache hit. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, Node, println};
use purebin_host::cache::Cache;
use purebin_posix::rerun::Action;
use purebin_posix as sys;
use sys::fs::{FileSystem, Files, Output, Publish, Ram};

purebin::entry!(setup);

/// The cached action "echo": Lua writing `word` into `/out/said.txt`.
fn echo(k: &mut Kernel, cache: &'static Cache, name: &'static str, argv: &'static [&'static str]) -> (&'static Action, &'static Output) {
    let p = k.program(purebin::include_aligned!("../bin/lua"), argv);
    p.named(name);
    let root = Ram::new();
    root.file("/script.lua", include_bytes!("../files/echo.lua"));
    let fds = sys::fd::Fds::new(p);
    let files = Files::new(fds, root);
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
    (cache.action("echo", p, files, out), out)
}

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let (a, _) = echo(k, cache, "a", &["lua", "/script.lua", "one"]);
    let (b, b_out) = echo(k, cache, "b", &["lua", "/script.lua", "two"]);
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
        let said = self.b_out.lookup(b"said.txt").ok().and_then(|n| self.b_out.contents(n)).unwrap_or(b"(nothing)\n");
        println!("b said: {}", core::str::from_utf8(said).unwrap_or("?").trim_end());
        println!("a: ran {}x, {} cache hits; b: ran {}x, {} cache hits", self.a.runs(), self.a.hits(), self.b.runs(), self.b.hits());
        purebin::exit(0);
    }
}
