//! Kernel for a labelled tool's key: records of a tool keyed by a label
//! (`Tool::identity`) stand for any kernel, so what the kernel image
//! held for it must be in them: its root (`Tool::root`) (the harness's files)
//! and its embedded binary. Four tools of one name and label, as four
//! kernels would have them: `a` executes; `b`, the same, waits for it and
//! hits; `c` has another `/etc/conf.txt` in its root (`Tool::root`) and `d`
//! another binary (which writes "v2 " first): both miss. Labelled records
//! are kept across tests, so whether a run executed or hit depends on
//! earlier ones: the output is each run's result, which a record of
//! another's would get wrong. See NOTES.md.

#![no_std]
#![no_main]

use purebin::exit_code::ExitCode;
use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::fs::{Ram, Var};
use sys::run::{Run, Tool};

purebin::entry!(setup);

/// The tool "conf" (`elf`: copies `/etc/conf.txt` to `/out/conf.txt`)
/// with `conf` in its root (`Tool::root`), labelled "conf 2"; its run.
fn conf(k: &mut Kernel, elf: &'static [u8], conf: &'static [u8]) -> &'static Run {
    let scratch = Ram::new();
    scratch.file("/etc/conf.txt", conf);
    let tool = Tool::new(k, "conf", elf, &[], c_syscalls);
    tool.root(scratch).identity("conf 2");
    tool.run(&["conf"], &[])
}

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    cache.use_for_runs();
    let elf = purebin::include_aligned!("../bin/conf");
    let a = conf(k, elf, b"one\n");
    let b = conf(k, elf, b"one\n");
    let c = conf(k, elf, b"two\n");
    let d = conf(k, purebin::include_aligned!("../bin/conf2"), b"one\n");
    let all = purebin::exit_code::first_failure(&[a, b, c, d]);
    k.exit_code(purebin_timeline::then(all, move |_| {
        for (name, run, what) in [("a", a, "the first"), ("b", b, "the same"), ("c", c, "another /etc/conf.txt"), ("d", d, "another binary")] {
            let out = run.output().tree().read("/out/conf.txt").map(|b| alloc::string::String::from_utf8_lossy(&b[..]).trim_end().into()).unwrap_or(alloc::string::String::from("-"));
            println!("{name} ({what}): status {:?}, out: {out}", run.status());
        }
    }));
}

extern crate alloc;

/// What the C program here (musl, stdio) calls, of process `p`.
fn c_syscalls(p: &'static purebin::Program, fds: &'static sys::fd::Fds, files: &'static sys::fs::Files) {
    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        CLOCK_NANOSLEEP   => sys::thread::clock_nanosleep,
        NANOSLEEP         => sys::thread::nanosleep,
        IOCTL             => sys::console::ioctl_not_a_tty,
        OPENAT            => files.openat(),
        READ              => fds.read(),
        READV             => fds.readv(),
        WRITE             => fds.write(),
        WRITEV            => fds.writev(),
        LSEEK             => fds.lseek(),
        CLOSE             => fds.close(),
        MMAP              => sys::mem::mmap,
        MUNMAP            => sys::mem::munmap,
        EXIT_GROUP        => sys::process::exit,
    });
}
