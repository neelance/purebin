//! Kernel for `overlay`: a program changing its inputs. It writes,
//! deletes, renames and maps files of a variable's tree at `/in`, tries a
//! read-only mount at `/store`, and changes its root: all of it goes into
//! its layer. It's a tool; its second run's execution sees an empty
//! layer and the inputs as they were. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;
use purebin_posix::fs::Tree;
use purebin_posix::run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let input = Tree::empty()
        .file("/a.txt", b"one\n")
        .file("/b.txt", b"two\n")
        .file("/c.txt", b"three\n")
        .file("/dir/x.txt", b"x\n")
        .file("/e.txt", b"five\n")
        .file("/sub/y.txt", b"y\n");
    let store = Tree::empty().file("/s.txt", b"stored\n");
    // A tool: its runs' inputs at /in and /store (read-only), its root a
    // tree it writes over.
    let tool = Tool::new(k, "overlay", purebin_machine::include_aligned!("../bin/overlay"), &["/in", "/store"], |p, fds, files| {
        purebin_machine::syscalls!(p, {
            SET_TID_ADDRESS   => purebin_posix::process::set_tid_address,
            IOCTL             => purebin_posix::console::ioctl_not_a_tty,
            EXIT_GROUP        => purebin_posix::process::exit,
            SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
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
    });
    tool.root(Tree::empty().file("/etc/greeting", b"hello\n").dir("/tmp")).read_only("/store");
    // Once more, to see what's left of the first run: the second
    // execution starts with an empty layer.
    let inputs = [input.into(), store.into()];
    let first = tool.run(&["overlay"], &inputs);
    let again = tool.run(&["overlay", "again"], &inputs);
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(first), purebin_posix::evaluate(again)], |_, _| {}));
}
