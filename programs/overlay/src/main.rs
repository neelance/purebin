//! Kernel for `overlay`: a program changing its inputs. It writes,
//! deletes, renames and maps files of a variable's tree at `/in`, tries a
//! read-only mount at `/store`, and changes its root. All of it goes into
//! its layer. It's a tool, and its second run's execution sees an empty
//! layer and the inputs as they were. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Kernel, println};
use purebin_posix::fs::Tree;
use purebin_posix::{fd, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let input = Tree::empty()
        .file("/a.txt", b"one\n")
        .file("/b.txt", b"two\n")
        .file("/c.txt", b"three\n")
        .file("/dir/x.txt", b"x\n")
        .file("/e.txt", b"five\n")
        .file("/f.txt", b"fourteen bytes\n")
        .symlink("/l", "a.txt")
        .file("/sub/y.txt", b"y\n");
    let store = Tree::empty().file("/s.txt", b"stored\n");
    // /store is read-only; the root is a tree it writes over.
    let tool = Tool::new(k, "/bin/overlay", &["/in", "/store"], |p, fds, files| {
        process::startup(p);
        fd::io(p, fds);
        fd::heap(p, fds); // brk (musl's malloc: opendir's buffer), mmap, munmap
        purebin_machine::syscalls!(p, {
            OPENAT     => files.openat(),
            NEWFSTATAT => files.newfstatat(),
            RENAMEAT   => files.renameat(),
            TRUNCATE   => files.truncate(),
            MKDIRAT    => files.mkdirat(),
            UNLINKAT   => files.unlinkat(),
            SYMLINKAT  => files.symlinkat(),
            GETDENTS64 => fds.getdents64(),
            FCNTL      => fds.fcntl(),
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
    async move {
        purebin_run::wait(first).await;
        let code = purebin_run::wait(again).await;
        // What a rename or a truncation keeps of the input is read: a
        // change to it changes the output.
        println!("what the first run read of the inputs it renamed or truncated");
        let kept = ["/in/c.txt ", "/in/sub/y.txt ", "/in/l ", "/in/f.txt "];
        for line in first.last_reads() {
            if kept.iter().any(|k| line.starts_with(k)) {
                println!("  {line}");
            }
        }
        code
    }
}
