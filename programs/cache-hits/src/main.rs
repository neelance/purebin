//! Kernel for a cached action whose program never ran: `b` is the same
//! action as `a` with the same inputs, so its first decision is a cache
//! hit. Another program (`c`) starting a run must not touch `b`'s read
//! sets, or an edit of their input wouldn't reach `b`. See NOTES.md.

#![no_std]
#![no_main]

use core::cell::Cell;

use purebin::{Kernel, Program, println};
use purebin_host::cache::Cache;
use purebin_posix::rerun::Action;
use purebin_posix as sys;
use sys::fs::{Files, Output, Publish, Ram, Source};

purebin::entry!(setup);

/// A Lua program running `script`, with `/src` from `src`; its `Files`.
fn lua(k: &mut Kernel, name: &'static str, script: &'static [u8], src: &'static Source) -> (&'static Program, &'static Files) {
    let p = k.program(purebin::include_aligned!("../bin/lua"), &["lua", "/script.lua"]);
    p.named(name);
    let root = Ram::new();
    root.file("/script.lua", script);
    let fds = sys::fd::Fds::new(p);
    let files = Files::new(fds, root);
    files.mount("/src", src);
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
    (p, files)
}

/// The same cached action "copy": `/src/in.txt` to `/out/copy.txt`.
fn copy(k: &mut Kernel, cache: &'static Cache, name: &'static str, src: &'static Source) -> (&'static Action, &'static Output) {
    let (p, files) = lua(k, name, include_bytes!("../files/copy.lua"), src);
    let out = Output::new(Publish::Exit);
    files.output("/out", out);
    (cache.action("copy", p, files, out), out)
}

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let src = Source::new();
    src.file("/in.txt", b"one\n");
    // a runs (a miss) and stores; b decides once a's rule is done: a hit.
    let (a, _) = copy(k, cache, "a", src);
    let (b, b_out) = copy(k, cache, "b", src);
    // c starts a run of its own once b published (it mounts b's output).
    let (c, c_files) = lua(k, "c", include_bytes!("../files/show.lua"), src);
    c_files.mount("/b", b_out);
    // b's output is demanded by c, which mounts it; a's by the driver.
    a.demand();
    k.exit_code(c);
    let script: &'static Script = alloc::boxed::Box::leak(alloc::boxed::Box::new(Script { src, a, b, c, edited: Cell::new(false) }));
    k.when_settled(move || script.settled()); // once nothing else has anything to do
}

extern crate alloc;

/// Edits the input once c has run, then reports how a and b ran.
struct Script {
    src: &'static Source,
    a: &'static Action,
    b: &'static Action,
    c: &'static Program,
    edited: Cell<bool>,
}

impl Script {
    /// Called when the kernel is settled ([`Kernel::when_settled`]): true if it did something.
    fn settled(&self) -> bool {
        if self.c.ended().is_none() {
            return false;
        }
        if !self.edited.replace(true) {
            println!("-- /src/in.txt edited");
            self.src.file("/in.txt", b"two\n");
            return true;
        }
        println!("a: ran {}x, {} cache hits; b: ran {}x, {} cache hits", self.a.runs(), self.a.hits(), self.b.runs(), self.b.hits());
        purebin::exit(0);
    }
}
