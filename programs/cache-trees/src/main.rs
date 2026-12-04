//! Kernel for trees stored in the action cache and read back from it:
//! a tree whose manifest is larger than a chunk (thousands of files in
//! packs, a large file, a symbolic link), then the same tree without one
//! directory, each stored under a key and read back from the host (a
//! named tree: `purebin_git`'s checkouts are stored this way). See
//! NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::task::Poll;

use purebin_graph::{ExitCode, Node, Step};
use purebin_host::cache::{Cache, Lookup};
use purebin_machine::{Kernel, println};
use purebin_posix::fs::{Tree, TreeBuilder};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let net = purebin_net::Net::new();
    let cache = purebin_host::cache::open(k, net, purebin_host::host_cache!());
    let big = tree();
    let smaller = big.remove("/pkg-07");
    let mut read = Vec::new();
    for (name, tree) in [("the tree", big), ("without /pkg-07", smaller)] {
        // Keyed by the tree's hash: the same key holds the same tree, in
        // this boot and in any other.
        let key = purebin_machine::hash::hex(&purebin_machine::hash::sha256(&[&b"cache-trees\0"[..], &tree.hash()].concat())).into_bytes();
        cache.put_named_tree(&key, &tree.view()).expect("stored");
        read.push(&*alloc::boxed::Box::leak(alloc::boxed::Box::new(ReadBack { name, cache, key, tree, lookup: RefCell::new(None), status: RefCell::new(None) })) as &'static dyn ExitCode);
    }
    k.exit_code(purebin_posix::evaluate(purebin_posix::graph::first_failure(&read)));
}

/// 3000 small files in 40 directories (`/pkg-NN/lib/fNNNN.js`, packed),
/// a file of 100 KiB (a blob of its own) and a symbolic link.
fn tree() -> Tree {
    let mut b = TreeBuilder::new();
    for i in 0..3000 {
        let text = format!("file {i}\n").repeat(1 + i % 50);
        b.file_bytes(&format!("/pkg-{:02}/lib/f{i:04}.js", i % 40), purebin_machine::Bytes::copy_of(text.as_bytes()).expect("memory"), i % 7 == 0);
    }
    b.file_bytes("/large.bin", purebin_machine::Bytes::copy_of(&[7; 100 << 10]).expect("memory"), false);
    b.symlink("/pkg-01/link", b"lib/f0001.js");
    b.finish()
}

/// A stored tree read back under its key: the same tree (its hash) or
/// not, reported once read.
struct ReadBack {
    name: &'static str,
    cache: &'static Cache,
    key: Vec<u8>,
    tree: Tree,
    lookup: RefCell<Option<Rc<Lookup>>>,
    status: RefCell<Option<u32>>,
}

impl Node for ReadBack {
    fn ready(&self) -> bool {
        self.status.borrow().is_some()
    }
    fn advance(&self) -> Step {
        let lookup = self.lookup.borrow_mut().get_or_insert_with(|| self.cache.lookup()).clone();
        let Poll::Ready(found) = self.cache.named_tree(&lookup, &self.key) else { return Step::WaitsOutside };
        *self.lookup.borrow_mut() = None;
        let same = found.as_ref().is_some_and(|t| t.hash() == self.tree.hash());
        let files = found.as_ref().map_or(0, |t| t.walk().len());
        println!("{}: read back {}, {files} entries", self.name, if same { "the same" } else { "something else" });
        *self.status.borrow_mut() = Some(if same { 0 } else { 1 });
        Step::Moved
    }
}

impl ExitCode for ReadBack {
    fn status(&self) -> Option<u32> {
        *self.status.borrow()
    }
}
