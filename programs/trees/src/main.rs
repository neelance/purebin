//! Kernel for `purebin_posix::fs::Tree` and `Var`: updates leave the old
//! tree as it was and share what they didn't touch, hashes follow
//! contents, a program reads a tree mounted read-only, and a variable
//! edited during a run doesn't change what that run sees. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;
use core::future::poll_fn;
use core::str;
use core::task::Poll;

use futures_channel::oneshot;
use futures_util::FutureExt;
use purebin_machine::syscall::{Ctx, Errno, SysResult};
use purebin_machine::{Bytes, Failure, Kernel, Process, hash, println};
use purebin_posix::fd::{Fds, S_IFDIR, S_IFLNK};
use purebin_posix::fs::{
    Access, FileSystem, Fetch, Files, Item, Listed, Listing, Lost, Source, Tree,
    TreeBuilder, TreeFs, Var,
};
use purebin_posix::{fd, mem, process};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let t1 = Tree::empty()
        .file("/src/a.txt", b"alpha\n")
        .file("/doc/readme", b"read me\n");
    let t2 = t1
        .file("/src/b.txt", b"beta\n")
        .symlink("/link", b"src/a.txt");
    println!(
        "t1 unchanged by t2's file: {}",
        t1.get("/src/b.txt").is_none()
    );
    println!("t2 shares /doc with t1: {}", t2.same_node(&t1, "/doc"));
    println!("t2 has its own /src: {}", !t2.same_node(&t1, "/src"));
    let t3 = Tree::empty()
        .symlink("/link", b"src/a.txt")
        .file("/src/b.txt", b"beta\n")
        .file("/doc/readme", b"read me\n")
        .file("/src/a.txt", b"alpha\n");
    println!(
        "built in another order, same hash: {}",
        t2.hash() == t3.hash()
    );
    println!("t1 and t2 hash differently: {}", t1.hash() != t2.hash());
    println!(
        "t2 without b.txt hashes as t1: {}",
        t2.remove("/src/b.txt").remove("/link").hash() == t1.hash()
    );
    let view: &'static TreeFs = Box::leak(Box::new(t2.view()));
    println!(
        "t2's view, read back, hashes as t2: {}",
        read_back(view).hash() == t2.hash()
    );
    // Overlaid: directories in both are overlaid; anything else in both is
    // the upper's.
    let upper = Tree::empty()
        .file("/src/a.txt", b"ALPHA\n")
        .file("/src/c.txt", b"gamma\n")
        .file("/doc", b"a file now\n");
    let o = Tree::overlay(&[t2.clone(), upper.clone()]);
    println!(
        "t2 overlaid: {:?}, /src/a.txt the upper's: {}, /doc a file: {}",
        texts(o.files()),
        o.read("/src/a.txt").as_deref() == Some(&b"ALPHA\n"[..]),
        o.read("/doc").is_some()
    );
    println!(
        "overlaid with nothing, hashes as t2: {}",
        Tree::overlay(&[t2.clone(), Tree::empty()]).hash() == t2.hash()
    );
    // The tree at a path, whatever is there; identities.
    let id = |t: Tree| t.identity();
    let (dir, file, none) = (t2.at("/src"), t2.at("/src/b.txt"), t2.at("/src/x"));
    println!(
        "at /src: {:?}; at /src/b.txt: {:?}; at /src/x, where nothing is, an empty directory: {}",
        texts(dir.files()),
        file.read("")
            .as_deref()
            .map(|b| str::from_utf8(b).unwrap_or("?")),
        id(none.clone()) == id(Tree::empty())
    );
    println!(
        "identity: sha256 of the hash {}; a named tree's at a path: {}",
        t2.identity() == alloc::format!("sha256:{}", hash::hex(&t2.hash())),
        t2.clone().named("store/abc-x").at("/bin/x").identity()
    );

    // An overlay's identity is made of its two trees'. The tree at a path
    // of it is identified by the overlay and the path.
    let hash = |t: Tree| t.hash();
    println!(
        "overlay: {}, over an empty directory itself: {}",
        o.identity().starts_with("overlay:"),
        id(Tree::overlay(&[t2.clone(), Tree::empty()])) == id(t2.clone())
    );
    println!(
        "at /doc the upper's: {}, at /link the lower's: {}, at /src both overlaid: {}, at /doc/readme hidden: {}",
        hash(o.at("/doc")) == hash(upper.at("/doc")),
        hash(o.at("/link")) == hash(t2.at("/link")),
        hash(o.at("/src"))
            == hash(Tree::empty()
                .file("/a.txt", b"ALPHA\n")
                .file("/b.txt", b"beta\n")
                .file("/c.txt", b"gamma\n")),
        hash(o.at("/doc/readme")) == hash(Tree::empty())
    );
    let store = Tree::empty().file("/bin/x", b"x\n").named("store/abc-x");
    println!(
        "over a named tree, where the upper has nothing, the named one's: {}",
        hash(Tree::overlay(&[store.clone(), upper.clone()]).at("/bin/x"))
            == hash(Tree::empty().file("/bin/x", b"x\n").at("/bin/x"))
    );
    let edited = Tree::overlay(&[t2.clone(), upper.file("/new", b"new\n")]);
    println!(
        "identified by the overlay and the path: at:<hex> {}, in two steps the same {}, another path another {}, the overlay changed elsewhere another {}",
        id(o.at("/src")).starts_with("at:"),
        id(o.at("/src").at("/a.txt")) == id(o.at("/src/a.txt")),
        id(o.at("/src")) != id(o.at("/doc")),
        id(o.at("/src")) != id(edited.at("/src"))
    );

    // A tree whose contents come later, as an action cache's do. The tree
    // at a path of it is there once its hash is known. An overlay over it
    // comes later too, and so does the tree at a path of that, with the
    // identities they have once here.
    let (came, late) = coming(&t2);
    let t = Tree::stored(t2.hash(), late);
    let over = Tree::overlay(&[t.clone(), upper.clone()]);
    let early = over.at("/src");
    println!(
        "to come: {}, /src not known yet {}; the overlay's identity already {}, its /src's {}",
        t.here().is_pending(),
        t.part("/src").now_or_never().is_none(),
        over.identity() == o.identity(),
        early.here().is_pending() && early.identity() == o.at("/src").identity()
    );
    came.set(true);
    println!(
        "here: {}, /src as t2's {}, the overlay as t2's {}, its /src too {}",
        over.here() == Poll::Ready(Ok(())),
        matches!(t.part("/src").now_or_never(), Some(Ok(s)) if s.identity() == t2.at("/src").identity()),
        over.hash() == o.hash(),
        early.here() == Poll::Ready(Ok(())) && early.hash() == o.at("/src").hash()
    );

    // A named tree whose contents come later: named, hashed and the same
    // at a path of it as one whose contents are here.
    let (came, late) = coming(&t2);
    let (named, here) = (Tree::to_come("n", late), t2.clone().named("n"));
    let same = |a: &Tree, b: &Tree| {
        a.identity() == b.identity() && a.hash() == b.hash() && a.digest() == b.digest()
    };
    let (src, src_here) = (named.at("/src"), here.at("/src"));
    let before = same(&named, &here) && same(&src, &src_here) && src.here().is_pending();
    came.set(true);
    println!(
        "named, to come: as if here {}, once here too {}",
        before,
        src.here() == Poll::Ready(Ok(()))
            && same(&named, &here)
            && same(&src, &src_here)
            && src.files() == src_here.files()
    );

    // Several layers at once. A file in the middle layer hides the bottom
    // one's directory; the top one's directory there hides that file.
    let bottom = Tree::empty().file("/a/x", b"x\n").file("/keep", b"k\n");
    let middle = Tree::empty().file("/a", b"a file\n");
    let top = Tree::empty().file("/a/y", b"y\n");
    let three = Tree::overlay(&[bottom.clone(), middle.clone(), top.clone()]);
    println!(
        "three layers: {:?}; grouped either way, the same identity: {}",
        texts(three.files()),
        [
            Tree::overlay(&[
                bottom.clone(),
                Tree::overlay(&[middle.clone(), top.clone()])
            ]),
            Tree::overlay(&[
                Tree::overlay(&[bottom.clone(), middle.clone()]),
                top.clone()
            ]),
        ]
        .iter()
        .all(|t| t.identity() == three.identity())
    );

    // A middle layer to come: what is at any path comes later, then is
    // what it'd have been.
    let (came, late) = coming(&middle);
    let mid = Tree::stored(middle.hash(), late);
    let waiting = Tree::overlay(&[bottom.clone(), mid, top.clone()]);
    let (y, keep) = (waiting.at("/a/y"), waiting.at("/keep"));
    println!(
        "middle to come: /a/y to come {}, /keep to come {}",
        y.here().is_pending(),
        keep.here().is_pending()
    );
    came.set(true);
    println!(
        "middle here: {}, /a/y the top's {}, /keep the bottom's {}, the whole as three's {}",
        waiting.here() == Poll::Ready(Ok(())) && keep.here() == Poll::Ready(Ok(())),
        y.here() == Poll::Ready(Ok(())) && y.read("").as_deref() == Some(&b"y\n"[..]),
        keep.read("").as_deref() == Some(&b"k\n"[..]),
        waiting.hash() == three.hash()
    );

    // An empty directory adds nothing to an overlay, whatever is below it,
    // known by its hash before its contents come; of only such layers it's
    // one.
    let nothing = Tree::stored(Tree::empty().hash(), coming(&Tree::empty()).1);
    println!(
        "an empty layer to come: over a directory {}, over a file {}, alone {}",
        id(Tree::overlay(&[upper.clone(), nothing.clone()])) == id(upper.clone()),
        id(Tree::overlay(&[file.clone(), nothing.clone()])) == id(file.clone()),
        id(Tree::overlay(&[nothing, Tree::empty()])) == id(Tree::empty())
    );

    // A tree that is here, but for the directory `/src` in it: an overlay
    // over that directory and the tree at a path in it wait for it, each
    // as with it here from the start.
    let (came, src) = coming(&t2.at("/src"));
    let mut b = TreeBuilder::new();
    b.dir_fetched("/src", t2.at("/src").hash(), src);
    let part = b.finish();
    let over = Tree::overlay(&[part.clone(), upper.clone()]);
    let asked = part.part("/src/a.txt");
    let pending = over.here().is_pending() && asked.clone().now_or_never().is_none();
    let src = part.at("/src").hash() == t2.at("/src").hash();
    came.set(true);
    println!(
        "a directory to come: at it, by its hash {}; over it and in it, to come {}, then as here {}",
        src,
        pending,
        over.here() == Poll::Ready(Ok(()))
            && hash(over.at("/src")) == hash(o.at("/src"))
            && matches!(asked.now_or_never(), Some(Ok(a)) if hash(a.clone()) == hash(t2.at("/src/a.txt")))
    );

    // Two thousand layers, folded one at a time as a chain of runs does:
    // a flat overlay, looked into and dropped without going deep (nested,
    // they overflowed the kernel's stack).
    let mut deep = bottom.clone();
    for i in 0..2000u32 {
        let layer = Tree::empty().file("/x", if i % 2 == 0 { b"even\n" } else { b"odd\n" });
        deep = Tree::overlay(&[deep, layer]);
    }
    println!(
        "2000 layers: /keep the bottom's {}, /x the last's {}",
        deep.at("/keep").read("").as_deref() == Some(&b"k\n"[..]),
        deep.at("/x").read("").as_deref() == Some(&b"odd\n"[..])
    );
    drop(deep);
    // An overlay of variables is made again when a layer's tree is
    // another, also one that only took a name.
    let (lower, top) = (Source::new(), Source::new());
    lower.set(t2.clone());
    top.set(upper.clone());
    let over = purebin_posix::fs::overlay(&[lower, top]);
    let before = over.tree().identity();
    lower.set(t2.clone().named("t2"));
    println!(
        "an overlay of variables, a layer named: a new identity {}, its layers' {}",
        over.tree().identity() != before,
        over.tree().identity()
            == Tree::overlay(&[t2.clone().named("t2"), upper.clone()]).identity()
    );

    // A file whose bytes are fetched, as a large result from the action
    // cache has them: until they come, a look at the tree has none, not
    // an empty file's.
    let (coming, came) = oneshot::channel();
    let bytes = async move { came.await.map_err(|_| Lost) };
    let mut b = TreeBuilder::new();
    b.file_fetched("/f", 3, hash::sha256(b"abc"), bytes.boxed_local().shared());
    let fetched = b.finish();
    let walked = |t: &Tree| match &t.walk()[..] {
        [(_, Item::File { bytes })] => bytes.as_deref().map(|b| b.to_vec()),
        _ => None,
    };
    let fview: &'static TreeFs = Box::leak(Box::new(fetched.view()));
    let node = fview.lookup(b"f").unwrap();
    let opened = fview.open(node, Access::READ).unwrap();
    println!(
        "fetched, not here: walk has no bytes {}, get none {}, read none {}, \
         an opened file EIO {}, its contents none {}",
        walked(&fetched).is_none(),
        matches!(fetched.get("/f"), Some(Item::File { bytes: None })),
        fetched.read("/f").is_none(),
        opened.read(&mut [0; 8], 0) == Err(Errno::EIO),
        opened.contents().is_none()
    );
    let _ = coming.send(Bytes::from_static(b"abc"));
    println!(
        "fetched, here: walk {:?}, read {:?}, the opened file {:?}",
        walked(&fetched).as_deref().map(|b| str::from_utf8(b).unwrap_or("?")),
        fetched.read("/f").as_deref().map(|b| str::from_utf8(b).unwrap_or("?")),
        opened.contents().as_deref().map(|b| str::from_utf8(b).unwrap_or("?"))
    );

    // Names are bytes: two that aren't UTF-8 walk as two paths, each its
    // own (a host directory's listing can hold such names).
    let odd = Tree::listed(Bytes2::hash(), Rc::new(Bytes2));
    let paths: Vec<Vec<u8>> = odd.walk().into_iter().map(|(p, _)| p).collect();
    println!(
        "names that aren't UTF-8, walked: {}",
        paths == [b"/\xfe".to_vec(), b"/\xff".to_vec()]
    );

    // `user/show.rs`: prints files of /data, then /src/a.txt twice.
    let p = k.process(purebin_machine::include_aligned!("../bin/show"), &["show"]);
    let fds = Fds::new(p);
    let files = Files::new(fds, Tree::empty());
    files.mount("/data", t2.clone());
    // A file, and a path with nothing there, mounted: a file at the path,
    // and an empty directory.
    files.mount("/one.txt", file);
    files.mount("/none", none);
    // A variable: the run is given the tree it holds as the run starts.
    let src = Source::new();
    src.file("/a.txt", b"one\n");
    files.mount("/src", src);
    // Between the run's two reads of /src/a.txt: a new tree.
    let edit = move |_ctx: &mut Ctx<'_>, _args: [u64; 6]| -> SysResult {
        src.file("/a.txt", b"two\n");
        println!(
            "-- /src/a.txt edited: the source now says {}",
            src.tree()
                .read("/a.txt")
                .as_deref()
                .map_or("?", |d| str::from_utf8(d).unwrap_or("?"))
                .trim_end()
        );
        Err(Errno::ENOENT)
    };
    c_syscalls(p, fds, files);
    purebin_machine::syscalls!(p, {
        UNLINKAT          => edit,
    });
    p
}

/// `tree` as contents that come once the harness sets the flag.
fn coming(tree: &Tree) -> (Rc<Cell<bool>>, Fetch<Tree>) {
    let came = Rc::new(Cell::new(false));
    let (flag, tree) = (came.clone(), tree.clone());
    let contents = poll_fn(move |_| match flag.get() {
        true => Poll::Ready(Ok(tree.clone())),
        false => Poll::Pending,
    });
    (came, contents.boxed_local().shared())
}

/// A directory of two links, named by bytes that aren't UTF-8.
struct Bytes2;

impl Bytes2 {
    const NAMES: [&'static [u8]; 2] = [b"\xfe", b"\xff"];

    /// Its hash, as a tree hashes a directory: each name and its entry's.
    fn hash() -> [u8; 32] {
        let mut link = hash::Sha256::new();
        link.update(b"l\0t");
        let link = link.finish();
        let mut h = hash::Sha256::new();
        h.update(b"d\0");
        for name in Bytes2::NAMES {
            h.update(name);
            h.update(b"\0");
            h.update(&link);
        }
        h.finish()
    }
}

impl Listing for Bytes2 {
    fn list(&self, _path: &[u8], _hash: &[u8; 32]) -> Vec<(Rc<[u8]>, Listed)> {
        Bytes2::NAMES
            .iter()
            .map(|n| (Rc::from(*n), Listed::Link(Rc::from(&b"t"[..]))))
            .collect()
    }
}

/// What the program here (musl, stdio) calls.
fn c_syscalls(p: &Process, fds: &'static Fds, files: &'static Files) {
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT => files.openat(),
    });
}

/// `paths` as text, for printing.
fn texts(paths: Vec<Vec<u8>>) -> Vec<String> {
    paths.iter().map(|p| String::from_utf8_lossy(p).into_owned()).collect()
}

/// Everything in `fs` as a tree, read through the file system's own
/// calls: files (their bytes shared), directories, links.
fn read_back(fs: &'static dyn FileSystem) -> Tree {
    let mut b = TreeBuilder::new();
    for (path, node) in purebin_posix::fs::walk(fs).expect("its directories are here") {
        let path = str::from_utf8(&path).expect("the test's names are text");
        match fs.stat(node).file_type() {
            S_IFDIR => b.dir(path),
            S_IFLNK => b.symlink(path, &fs.readlink(node).expect("a link has a target")),
            _ => b.file_bytes(path, fs.contents(node).expect("a tree's file is here")),
        }
    }
    b.finish()
}
