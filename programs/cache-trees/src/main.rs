//! Kernel for trees stored in the action cache and read back from it.
//! Two trees are each stored under a key and read back from the host, as
//! named trees (`purebin_git`'s checkouts are stored this way): one whose
//! manifest is larger than a chunk (thousands of files in packs, a large
//! file, a symbolic link, the binary `sum`), and the same tree without one
//! directory. The second, read back with none of its files here, is stored
//! again and read back, and so is a part of it, kept as a run's output's
//! part is: both are cut from its manifest, no file's bytes needed. A run
//! writing one file over it keeps the files it didn't write without
//! fetching them. Last, `sum`, run from the first tree read back, reads
//! every file of it, each fetched when opened. See NOTES.md.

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
use purebin_graph::{Node, Step};
use purebin_machine::{Bytes, Failure, Kernel, Process, hash, println};
use purebin_net::Net;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree, TreeBuilder, Use, Var};
use purebin_posix::{fd, mem, process};
use purebin_run::{Engine, Tool};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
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
        cache.put_named_tree(&key, &tree).expect("stored");
        read.push(Box::leak(Box::new(ReadBack {
            name,
            cache,
            key,
            tree,
            again: None,
            part: "",
            lookup: RefCell::new(None),
            status: RefCell::new(None),
            got: RefCell::new(None),
            said: RefCell::new(None),
        })));
    }
    // The second tree as read back, stored again under a key of its own
    // and read back. None of its files is here yet (they're fetched when
    // opened), so it's stored by its manifest's lines, which say where the
    // cache has its files, not by their bytes.
    let smaller = read[1].tree.clone();
    let key = hash::hex(&hash::sha256(
        &[&b"cache-trees again\0"[..], &smaller.hash()].concat(),
    ))
    .into_bytes();
    let again: &'static ReadBack = Box::leak(Box::new(ReadBack {
        name: "read back, stored again",
        cache,
        key,
        tree: smaller.clone(),
        again: Some(read[1]),
        part: "",
        lookup: RefCell::new(None),
        status: RefCell::new(None),
        got: RefCell::new(None),
        said: RefCell::new(None),
    }));
    // A part of it, kept as a run's output's part is once an execution
    // reads it (`Engine::keep`): its lines of the manifest, under the
    // part's own hash. Read back by that hash.
    let part: &'static ReadBack = Box::leak(Box::new(ReadBack {
        name: "a part of it, kept",
        cache,
        key: Vec::new(),
        tree: smaller.at("/pkg-05"),
        again: Some(read[1]),
        part: "pkg-05",
        lookup: RefCell::new(None),
        status: RefCell::new(None),
        got: RefCell::new(None),
        said: RefCell::new(None),
    }));
    // `sum` from the first tree read back, over it. Its binary and every
    // file it opens are fetched then.
    let sum = Tool::new(k, "/in/bin/sum", c_syscalls)
        .mount("/in", read[0])
        .run(&[]);
    // `sum` writing a file beside others over the tree read back and
    // stored again, none of its files here. With its output overlaid on
    // that tree, the files it didn't write are the input's, not fetched.
    let writer = Tool::new(k, "/in/bin/sum", c_syscalls).mount("/in", again);
    let wrote = writer.run(&["/in/pkg-03/lib/new.txt"]);
    let expected = again.tree.file("/pkg-03/lib/new.txt", b"written\n").hash();
    // The two trees are read back together, and each says what it found
    // once both have: their answers come in either order.
    let forged = forged(cache);
    async move {
        read_back(&read).await;
        read.iter().for_each(|r| r.say());
        read_back(&[again]).await;
        again.say();
        read_back(&[part]).await;
        part.say();
        let code = purebin_run::wait(wrote).await;
        let out = wrote.outcome().map_or_else(Tree::empty, |(_, t)| t);
        let same = Tree::overlay(&[again.tree.clone(), out.at("/in")]).hash() == expected;
        println!(
            "a file written, overlaid on unwritten ones (exit {}): the rest {}",
            purebin_machine::exit::code(code),
            if same { "kept as they were" } else { "changed" }
        );
        purebin_run::wait(sum).await?;
        // Last, as a blob found damaged is lost for the boot: a manifest
        // whose `p` line puts a file where its bytes aren't.
        read_back(&[forged]).await;
        forged.say();
        let had = purebin_run::tree(forged).await.is_ok();
        println!("the file's bytes: {}", if had { "had" } else { "can't be had" });
        Ok(())
    }
}

/// A tree of one file, `hello\n`, stored with a forged manifest: its `p`
/// line says the file is at the start of `/large.bin`'s blob, where other
/// bytes are. Its manifest reads back, but that slice doesn't have the
/// file's hash, so its bytes can't be had (they would be `/large.bin`'s).
fn forged(cache: &'static Cache) -> &'static ReadBack {
    let tree = Tree::empty().file("/hello", b"hello\n");
    let hello = hash::hex(&hash::sha256(b"hello\n"));
    let large = hash::hex(&hash::sha256(&[7; 400 << 10]));
    let manifest = format!("p\t{hello} 6\t{large} {} 0\thello\n", 400 << 10);
    let blob = hash::hex(&hash::sha256(manifest.as_bytes()));
    let record = format!("tree {blob} {}\n", manifest.len());
    cache.put(b"cas", blob.as_bytes(), manifest.into_bytes());
    let key = hash::hex(&hash::sha256(&[&b"cache-trees forged\0"[..], &tree.hash()].concat()));
    cache.put(b"ac", key.as_bytes(), record.into_bytes());
    Box::leak(Box::new(ReadBack {
        name: "a file at another's offset",
        cache,
        key: key.into_bytes(),
        tree,
        again: None,
        part: "",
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
/// (`user/sum.rs`) at `/bin/sum`. Read back, its files are fetched when
/// opened.
fn tree() -> Tree {
    let mut b = TreeBuilder::new();
    b.file_bytes(
        "/bin/sum",
        Bytes::from_static(purebin_machine::include_aligned!("../bin/sum")),
    );
    for i in 0..3000 {
        let text = format!("file {i}\n").repeat(1 + i % 50);
        b.file_bytes(
            format!("/pkg-{:02}/lib/f{i:04}.js", i % 40),
            Bytes::copy_of(text.as_bytes()).expect("memory"),
        );
    }
    b.file_bytes(
        "/large.bin",
        Bytes::copy_of(&[7; 400 << 10]).expect("memory"),
    );
    b.symlink("/pkg-01/link", b"lib/f0001.js");
    // Names are bytes: two that would be the same as text.
    b.symlink(b"/pkg-03/\xfe", b"lib");
    b.symlink(b"/pkg-03/\xff", b"lib");
    b.finish()
}

/// A stored tree read back under its key, reported once read: the same
/// tree (by hash) or not.
struct ReadBack {
    name: &'static str,
    cache: &'static Cache,
    key: Vec<u8>,
    tree: Tree,
    /// A tree read back, to store first once it's read: under `key`, or
    /// its part at `part` kept under its own hash, read back by it.
    again: Option<&'static ReadBack>,
    part: &'static str,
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
            let stored = match self.part {
                "" => self.cache.put_named_tree(&self.key, &got),
                part => {
                    self.cache.keep(&got, part.as_bytes(), Use::Contents); // stored once polled
                    Ok(())
                }
            };
            if let Err(e) = stored {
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
        // A part is stored when the cache is next polled, before the host
        // answers this read; the contents read back mark it kept only
        // once read, after this. So kept here means stored this boot,
        // and with none of its files' bytes here, cut from the manifest
        // (an earlier boot's record would be read back the same).
        let stored = self.part.is_empty() || self.cache.contents_kept(&self.tree.hash());
        let found = match self.part {
            "" => self.cache.named_tree(&lookup, &self.key),
            _ => self.cache.stored_tree(&lookup, &self.tree.hash()),
        };
        let Poll::Ready(found) = found else {
            return Step::WaitsOutside;
        };
        *self.lookup.borrow_mut() = None;
        if !stored {
            *self.said.borrow_mut() = Some(format!("{}: not stored", self.name));
            *self.status.borrow_mut() = Some(1);
            return Step::Moved;
        }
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

/// `nodes` read back: done once each has found what it found (each says
/// its own, [`ReadBack::say`]).
fn read_back(nodes: &[&'static ReadBack]) -> impl Future<Output = ()> + use<> {
    purebin_run::until(nodes.iter().map(|&n| n as &'static dyn Node).collect())
}

/// The tree read back (empty until then), as an input of a run.
impl Var for ReadBack {
    fn tree(&self) -> Tree {
        self.got.borrow().clone().unwrap_or_else(Tree::empty)
    }
}
