//! Kernel for `overlay`: a program changing its inputs. It writes,
//! deletes, renames and maps files of a variable's tree at `/in`, tries a
//! read-only mount at `/store`, and changes its root: all of it goes into
//! its layer. Its second run sees an empty layer and the inputs as they
//! were. See NOTES.md.

#![no_std]
#![no_main]

use purebin::Kernel;
use purebin_posix as sys;
use purebin_timeline::Timeline;
use sys::fs::Tree;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let p = k.program(purebin::include_aligned!("../bin/overlay"), &["overlay"]);
    let input = Tree::empty()
        .file("/a.txt", b"one\n")
        .file("/b.txt", b"two\n")
        .file("/c.txt", b"three\n")
        .file("/dir/x.txt", b"x\n")
        .file("/e.txt", b"five\n")
        .file("/sub/y.txt", b"y\n");
    let root = sys::fs::Ram::new();
    root.file("/etc/greeting", b"hello\n").dir("/tmp");
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, root);
    files.mount("/in", Timeline::new(&[("the input", input)]));
    files.mount_read_only("/store", Tree::empty().file("/s.txt", b"stored\n").mount());

    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        IOCTL             => sys::console::ioctl_not_a_tty,
        EXIT_GROUP        => sys::process::exit,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        OPENAT            => files.openat(),
        NEWFSTATAT        => files.newfstatat(),
        RENAMEAT          => files.renameat(),
        MKDIRAT           => files.mkdirat(),
        UNLINKAT          => files.unlinkat(),
        READ              => fds.read(),
        WRITE             => fds.write(),
        WRITEV            => fds.writev(),
        CLOSE             => fds.close(),
        GETDENTS64        => fds.getdents64(),
        LSEEK             => fds.lseek(),
        FCNTL             => fds.fcntl(),
        MMAP              => fds.mmap(),
        MUNMAP            => fds.munmap(),
    });
    // Once more, to see what's left of the first run.
    k.exit_code(purebin_timeline::steps(p, 2, move |step, _| {
        if step == 0 {
            p.set_argv(&["overlay", "again"]);
            p.rerun();
        }
    }));
}
