//! Kernel for trees stored in the action cache and read back from it.
//! Two trees are each stored under a key and read back from the host, as
//! named trees (`purebin_git`'s checkouts are stored this way): one whose
//! manifest is larger than a chunk (thousands of files in packs, a large
//! file, a symbolic link, the binary `sum`), and the same tree without one
//! directory. The second, read back with none of its files here, is stored
//! again and read back. A run writing one file over it keeps the files it
//! didn't write without fetching them. Last, `sum`, run from the first
//! tree read back, reads every file of it, each fetched when opened. See
//! NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::task::Poll;

use purebin_cache::{Cache, Lookup};
use purebin_graph::{ExitCode, Node, Step};
use purebin_machine::{Bytes, Kernel, Process, hash, println};
use purebin_net::Net;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Fetch, Files, Tree, TreeBuilder, Var};
use purebin_posix::{fd, mem, process};
use purebin_run::{Tool, graph};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    let big = tree();
    let smaller = big.remove("/pkg-07");
    let mut read: Vec<&'static ReadBack> = Vec::new();
    for (name, tree) in [("the tree", big), ("without /pkg-07", smaller)] {
        // Keyed by the tree's hash, so the same key holds the same tree in
        // this boot and in any other.
        let key = hash::hex(&hash::sha256(
            &[&b"cache-trees\0"[..], &tree.hash()].concat(),
        ))
        .into_bytes();
        cache.put_named_tree(&key, &tree.view()).expect("stored");
        read.push(Box::leak(Box::new(ReadBack {
            name,
            cache,
            key,
            tree,
            again: None,
            lookup: RefCell::new(None),
            status: RefCell::new(None),
            got: RefCell::new(None),
            said: RefCell::new(None),
        })));
    }
    // The second tree as read back, stored again under a key of its own
    // and read back. None of its files is here yet (they're fetched when
    // opened), so it's stored by where the cache has its files, not their
    // bytes.
    let smaller = read[1].tree.clone();
    let key = hash::hex(&hash::sha256(
        &[&b"cache-trees again\0"[..], &smaller.hash()].concat(),
    ))
    .into_bytes();
    let again: &'static ReadBack = Box::leak(Box::new(ReadBack {
        name: "read back, stored again",
        cache,
        key,
        tree: smaller,
        again: Some(read[1]),
        lookup: RefCell::new(None),
        status: RefCell::new(None),
        got: RefCell::new(None),
        said: RefCell::new(None),
    }));
    // `sum` from the first tree read back, over it. Its binary and every
    // file it opens are fetched then.
    let sum = Tool::new(k, "/in/bin/sum", &["/in"], c_syscalls).run(&[], &[read[0].into()]);
    // `sum` writing a file beside others over the tree read back and
    // stored again, none of its files here. With its output overlaid on
    // that tree, the files it didn't write are the input's, not fetched.
    let writer = Tool::new(k, "/in/bin/sum", &["/in"], c_syscalls);
    let wrote = writer.run(&["/in/pkg-03/lib/new.txt"], &[again.into()]);
    let expected = again.tree.file("/pkg-03/lib/new.txt", b"written\n").hash();
    let codes: Vec<&'static dyn ExitCode> =
        read.iter().map(|r| *r as &'static dyn ExitCode).collect();
    // The two trees are read back together, and each says what it found
    // once both have: their answers come in either order.
    let both = graph::first_failure(&codes);
    let forged = forged(cache);
    async move {
        purebin_run::wait(both).await;
        read.iter().for_each(|r| r.say());
        purebin_run::wait(again).await;
        again.say();
        let code = purebin_run::wait(wrote).await;
        let out = wrote.outcome().map_or_else(Tree::empty, |(_, t)| t);
        let same = Tree::overlay(&[again.tree.clone(), out.at("/in")]).hash() == expected;
        println!(
            "a file written, overlaid on unwritten ones (exit {code}): the rest {}",
            if same { "kept as they were" } else { "changed" }
        );
        let code = purebin_run::wait(sum).await;
        // Last, as a blob found damaged is lost for the boot: a manifest
        // whose `p` line puts a file where its bytes aren't.
        purebin_run::wait(forged).await;
        forged.say();
        code
    }
}

/// A tree of one file, `hello\n`, stored with a `p` line that says it's
/// at the start of `/large.bin`'s blob (`Fetch::stored_at`), where other
/// bytes are: read back, that slice doesn't have the file's hash, so the
/// tree isn't read back (it would be, with `/large.bin`'s bytes as the
/// file's).
fn forged(cache: &'static Cache) -> &'static ReadBack {
    struct Elsewhere;
    impl Fetch for Elsewhere {
        fn get(&self) -> Result<Bytes, Option<u64>> {
            Err(None)
        }
        fn stored_at(&self) -> Option<Vec<u8>> {
            let large = hash::hex(&hash::sha256(&[7; 400 << 10]));
            Some(format!("{large} {} 0", 400 << 10).into_bytes())
        }
    }
    let mut b = TreeBuilder::new();
    b.file_fetched("/hello", 6, hash::sha256(b"hello\n"), Rc::new(Elsewhere));
    let tree = b.finish();
    let key = hash::hex(&hash::sha256(&[&b"cache-trees forged\0"[..], &tree.hash()].concat()));
    cache.put_named_tree(key.as_bytes(), &tree.view()).expect("stored");
    Box::leak(Box::new(ReadBack {
        name: "a file at another's offset",
        cache,
        key: key.into_bytes(),
        tree,
        again: None,
        lookup: RefCell::new(None),
        status: RefCell::new(None),
        got: RefCell::new(None),
        said: RefCell::new(None),
    }))
}

/// What `sum` (musl, stdio) calls.
fn c_syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT     => files.openat(),
        NEWFSTATAT => files.newfstatat(),
        FSTAT      => fds.fstat(),
        FCNTL      => fds.fcntl(),
        GETDENTS64 => fds.getdents64(),
    });
}

/// 3000 small files in 40 directories (`/pkg-NN/lib/fNNNN.js`, packed), a
/// file of 400 KiB (a blob of its own), a symbolic link and `sum`
/// (`user/sum.rs`) at `/bin/sum`. The tree is over the cache's `EAGER`, so
/// read back, its files are fetched when opened.
fn tree() -> Tree {
    let mut b = TreeBuilder::new();
    b.file_bytes(
        "/bin/sum",
        Bytes::from_static(purebin_machine::include_aligned!("../bin/sum")),
    );
    for i in 0..3000 {
        let text = format!("file {i}\n").repeat(1 + i % 50);
        b.file_bytes(
            &format!("/pkg-{:02}/lib/f{i:04}.js", i % 40),
            Bytes::copy_of(text.as_bytes()).expect("memory"),
        );
    }
    b.file_bytes(
        "/large.bin",
        Bytes::copy_of(&[7; 400 << 10]).expect("memory"),
    );
    b.symlink("/pkg-01/link", b"lib/f0001.js");
    b.finish()
}

/// A stored tree read back under its key, reported once read: the same
/// tree (by hash) or not.
struct ReadBack {
    name: &'static str,
    cache: &'static Cache,
    key: Vec<u8>,
    tree: Tree,
    /// A tree read back, to store under `key` first once it's read.
    again: Option<&'static ReadBack>,
    lookup: RefCell<Option<Rc<Lookup>>>,
    status: RefCell<Option<u32>>,
    got: RefCell<Option<Tree>>,
    /// What it found, said by its phase's report.
    said: RefCell<Option<String>>,
}

impl ReadBack {
    fn say(&self) {
        if let Some(said) = &*self.said.borrow() {
            println!("{said}");
        }
    }
}

impl Node for ReadBack {
    fn ready(&self) -> bool {
        self.status.borrow().is_some()
    }
    fn advance(&self) -> Step {
        if let Some(from) = self.again
            && self.lookup.borrow().is_none()
        {
            let got = from.got.borrow().clone().expect("read back before");
            if let Err(e) = self.cache.put_named_tree(&self.key, &got.view()) {
                *self.said.borrow_mut() =
                    Some(format!("{}: storing failed: errno {}", self.name, e.0));
                *self.status.borrow_mut() = Some(1);
                return Step::Moved;
            }
        }
        let lookup = self
            .lookup
            .borrow_mut()
            .get_or_insert_with(|| self.cache.lookup())
            .clone();
        let Poll::Ready(found) = self.cache.named_tree(&lookup, &self.key) else {
            return Step::WaitsOutside;
        };
        *self.lookup.borrow_mut() = None;
        let same = found.as_ref().is_some_and(|t| t.hash() == self.tree.hash());
        // Counted without fetching them: none is here before `sum`.
        let files = found.as_ref().map_or(0, |t| t.files().len());
        *self.said.borrow_mut() = Some(format!(
            "{}: read back {}, {files} files",
            self.name,
            if same { "the same" } else { "something else" }
        ));
        *self.status.borrow_mut() = Some(if same { 0 } else { 1 });
        *self.got.borrow_mut() = found;
        Step::Moved
    }
}

impl ExitCode for ReadBack {
    fn status(&self) -> Option<u32> {
        *self.status.borrow()
    }
}

/// The tree read back (empty until then), as an input of a run.
impl Var for ReadBack {
    fn tree(&self) -> Tree {
        self.got.borrow().clone().unwrap_or_else(Tree::empty)
    }
}
