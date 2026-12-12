//! Kernel for `overlay`: a program changing its inputs. It writes,
//! deletes, renames and maps files of a variable's tree at `/in`, tries a
//! read-only mount at `/store`, and changes its root. All of it goes into
//! its layer. It's a tool, and its second run's execution sees an empty
//! layer and the inputs as they were. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;
use purebin_posix::fs::Tree;
use purebin_posix::{fd, mem, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let input = Tree::empty()
        .file("/a.txt", b"one\n")
        .file("/b.txt", b"two\n")
        .file("/c.txt", b"three\n")
        .file("/dir/x.txt", b"x\n")
        .file("/e.txt", b"five\n")
        .file("/sub/y.txt", b"y\n");
    let store = Tree::empty().file("/s.txt", b"stored\n");
    // /store is read-only; the root is a tree it writes over.
    let tool = Tool::new(k, "/bin/overlay", &["/in", "/store"], |p, fds, files| {
        process::startup(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT     => files.openat(),
            NEWFSTATAT => files.newfstatat(),
            RENAMEAT   => files.renameat(),
            MKDIRAT    => files.mkdirat(),
            UNLINKAT   => files.unlinkat(),
            SYMLINKAT  => files.symlinkat(),
            GETDENTS64 => fds.getdents64(),
            FCNTL      => fds.fcntl(),
            MMAP       => fds.mmap(),
            MUNMAP     => fds.munmap(),
            // musl's malloc (opendir's buffer) starts with the break.
            BRK        => mem::brk,
        });
    })
    .files(
        "/bin",
        Tree::empty().file(
            "/overlay",
            purebin_machine::include_aligned!("../bin/overlay"),
        ),
    );
    tool.root(Tree::empty().file("/etc/greeting", b"hello\n").dir("/tmp"))
        .read_only("/store");
    // Once more, to see what's left of the first run: the second execution
    // starts with an empty layer.
    let inputs = [input.into(), store.into()];
    let first = tool.run(&[], &inputs);
    let again = tool.run(&["again"], &inputs);
    purebin_run::task(async move {
        purebin_run::wait(first).await;
        purebin_run::wait(again).await
    })
}
