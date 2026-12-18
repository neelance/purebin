//! Stored trees: how a tree becomes blobs and a manifest, and how it's
//! read back, all of it or a part, and made again when the host lost some
//! of it. The crate docs (**Entries**, **What's stored of a tree**,
//! **Trees**) have the model.

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::future::poll_fn;
use core::ops::Range;
use core::task::{Poll, ready};
use core::{mem, ptr};

use futures_util::FutureExt;
use futures_util::future::{LocalBoxFuture, Shared};
use purebin_machine::hash::{hex, sha256};
use purebin_machine::{Bytes, Errno};
use purebin_posix::fd::{S_IFDIR, S_IFLNK};
use purebin_posix::fs::{self, Fetch, FileSystem, Lost, Tree, TreeBuilder, Use};
use purebin_run::Run;

use purebin_cache_format::{self as tree_format, Entry, Line, Ref, unhex};

use super::{Cache, Data, Lookup, Write, ac_key};


impl Cache {
    /// The tree `again` is of, from its contents' record
    /// ([`put_contents`](Self::put_contents)), with the blobs its files
    /// are in.
    pub(super) fn contents(
        &self,
        l: &Rc<Lookup>,
        again: &Rc<Again>,
    ) -> Poll<Option<(Tree, ReadFrom)>> {
        let hash = &again.hash();
        let got = match self.named(l, &contents_key(hash), "tree ") {
            Poll::Ready(Some(r)) => match self.tree(l, &r.text(), again) {
                Poll::Ready(Some((tree, _))) if tree.hash() != *hash => {
                    purebin_machine::klog!(
                        "cache: the tree stored as {} doesn't have that hash",
                        hex(hash)
                    );
                    None
                }
                other => ready!(other),
            },
            other => ready!(other.map(|_| None)),
        };
        match &got {
            Some((_, from)) => drop(self.kept.borrow_mut().insert(*hash, from.blobs.clone())),
            None => {
                purebin_machine::klog!("cache: the contents of output {} can't be had", hex(hash))
            }
        }
        Poll::Ready(got)
    }

    /// Stores the contents of `tree`, the tree at `path` of `whole`, its
    /// files and manifest, under its hash in `ac`, unless the host has
    /// them ([`put_manifest`](Self::put_manifest)).
    fn put_contents(&self, tree: &Tree, whole: &Tree, path: &[u8]) -> Result<(), Errno> {
        let hash = tree.hash();
        if self
            .kept
            .borrow()
            .get(&hash)
            .is_some_and(|blobs| !self.lost_any(blobs))
        {
            return Ok(());
        }
        let (manifest, blobs) = self.put_manifest(tree, whole, path)?;
        self.put(
            b"ac",
            &contents_key(&hash),
            [&b"tree "[..], &manifest.text(), b"\n"].concat(),
        );
        self.kept.borrow_mut().insert(hash, blobs);
        Ok(())
    }

    /// Stores `tree`, the tree at `path` of `whole`, and returns its
    /// manifest's reference and the blobs of the host's its files are in.
    /// A tree the cache read this boot, or a part of one, is its manifest's
    /// lines under `path` ([`cut`](Self::cut)): its files are where they
    /// are, and none of their bytes is needed. Any other tree has its
    /// files' bytes (an execution's output, the harness's), which are
    /// stored ([`put_tree`](Self::put_tree)); a file without them can't be
    /// stored (`EIO`), and nothing is.
    pub(super) fn put_manifest(
        &self,
        tree: &Tree,
        whole: &Tree,
        path: &[u8],
    ) -> Result<(Ref, Vec<Vec<u8>>), Errno> {
        match self.cut(&whole.hash(), path) {
            Some((lines, blobs)) => Ok((self.put_lines(lines), blobs)),
            None => Ok((self.put_tree(&tree.view())?, Vec::new())),
        }
    }

    /// The manifest lines of the tree at `path` (normalized, `""` for all
    /// of it) of the tree whose hash is `hash`, cut from that tree's
    /// manifest if the cache read it this boot ([`tree`](Self::tree):
    /// its blobs are kept for the boot), their paths relative to `path`,
    /// and the blobs its files are in. `None` if it didn't, if `path`
    /// isn't a directory there, or if one of those blobs was lost. A part
    /// of a tree is its lines under the part's path, since a tree's part
    /// is what's at that path, links not followed (`Tree::at`).
    fn cut(&self, hash: &[u8; 32], path: &[u8]) -> Option<(Vec<Vec<u8>>, Vec<Vec<u8>>)> {
        let manifest = self.trees.borrow().get(hash)?.from.get()?.manifest.clone();
        let kept = |r: &Ref| Poll::Ready(self.shared.borrow().get(&r.hash).cloned());
        let mut lines = Vec::new();
        // Every blob of it is here, so the lines are never pending.
        let data = self.shared.borrow().get(&manifest.hash).cloned()?;
        let Poll::Ready(Some(())) = tree_format::manifest_lines(&kept, data, &mut lines) else {
            return None;
        };
        let (cut, blobs) = tree_format::cut(&lines, path)?;
        (!self.lost_any(&blobs)).then_some((cut, blobs))
    }

    /// Stores the tree in `fs`, its files and its manifest as blobs, and
    /// returns the manifest's reference. The tree and every file's bytes
    /// must be here (`EIO` if not). Small files go into packs, so a tree
    /// of many (`node_modules`) isn't as many writes; a larger file is its
    /// own blob, stored once whichever trees hold it
    /// ([`tree_format::tree_lines`]).
    fn put_tree(&self, fs: &dyn FileSystem) -> Result<Ref, Errno> {
        let (mut entries, mut bytes) = (Vec::new(), Vec::new());
        for (path, node) in fs::entries(fs)? {
            let st = fs.stat(node);
            let entry = match st.file_type() {
                S_IFDIR => Entry::Dir,
                S_IFLNK => Entry::Link(fs.readlink(node).map_or(Vec::new(), |t| t.to_vec())),
                _ => {
                    // Trees and outputs have their files' bytes in memory,
                    // shared with the write, not copied.
                    let data = fs.contents(node).ok_or(Errno::EIO)?;
                    // The tree keeps its files' SHA-256 once computed (its
                    // own hash needed them): not hashed again.
                    let sha = fs.content_hash(node).unwrap_or_else(|| sha256(data.as_slice()));
                    let size = data.len();
                    if size > tree_format::PACKED {
                        let blob = Ref::with(&sha, size);
                        self.writes.borrow_mut().push(Write::Put(blob.path(), Data::Bytes(data)));
                    } else {
                        bytes.push((entries.len(), data));
                    }
                    Entry::File { sha, size }
                }
            };
            entries.push((path, entry));
        }
        let bytes: BTreeMap<usize, Bytes> = bytes.into_iter().collect();
        let lines = tree_format::tree_lines(&entries, &mut |members| {
            let mut pack = Vec::new();
            for i in members {
                pack.extend_from_slice(bytes[i].as_slice());
            }
            self.put_blob(pack)
        });
        Ok(self.put_lines(lines))
    }

    /// Stores a manifest's lines, sorted by path, and returns the
    /// reference of its root ([`tree_format::store_lines`]).
    fn put_lines(&self, lines: Vec<Vec<u8>>) -> Ref {
        tree_format::store_lines(lines, &sha256, &mut |data| self.put_blob(data))
    }

    /// The tree whose manifest `manifest` refers to ([`Ref`]), read from
    /// the manifest and its chunks ([`put_lines`](Self::put_lines)). Its
    /// files' bytes are read when a program opens one ([`Blob`]: a file's
    /// own blob, or a pack, read once for all its files).
    /// Bytes that can't be had then are in what `again` makes.
    pub(super) fn tree(
        &self,
        l: &Rc<Lookup>,
        manifest: &[u8],
        again: &Rc<Again>,
    ) -> Poll<Option<(Tree, ReadFrom)>> {
        let Some(r) = Ref::parse(manifest) else {
            return Poll::Ready(None);
        };
        // Kept for the boot, with its chunks: a part of the tree is stored
        // by its lines ([`cut`](Self::cut)).
        let Some(manifest) = ready!(l.shared(&r)) else {
            return Poll::Ready(None);
        };
        let mut lines = Vec::new();
        if ready!(tree_format::manifest_lines(&|r| l.shared(r), manifest, &mut lines)).is_none() {
            return Poll::Ready(None);
        }
        let mut tree = TreeBuilder::new();
        // Each blob, and its load, which its files' futures share.
        let mut blobs: BTreeMap<Vec<u8>, (Rc<Blob>, BlobBytes)> = BTreeMap::new();
        for (chunk, range) in &lines {
            let line = &chunk[range.clone()];
            // The file's own reference, the blob it is in, and where in it.
            let (p, file, blob, at) = match Line::parse(line) {
                Some(Line::Dir { path }) => {
                    tree.dir(path);
                    continue;
                }
                Some(Line::Link { target, path }) => {
                    tree.symlink(path, target);
                    continue;
                }
                Some(Line::File { blob, path }) => {
                    let at = 0..blob.size as usize;
                    (path, blob.clone(), blob, at)
                }
                Some(Line::Packed {
                    file,
                    pack,
                    offset,
                    path,
                }) => {
                    let at = offset..offset + file.size as usize;
                    (path, file, pack, at)
                }
                _ => return Poll::Ready(None),
            };
            let Some(sha) = unhex(&file.hash) else {
                return Poll::Ready(None);
            };
            let (blob, load) = blobs.entry(blob.hash.clone()).or_insert_with(|| {
                let blob = Rc::new(Blob {
                    again: again.clone(),
                    r: blob,
                    parts: RefCell::default(),
                });
                (blob.clone(), blob.load())
            });
            let index = {
                let mut parts = blob.parts.borrow_mut();
                parts.push((at, sha));
                parts.len() - 1
            };
            let bytes = load.clone().map(move |all| all?[index].clone().ok_or(Lost));
            tree.file_fetched(p, file.size as usize, sha, bytes.boxed_local().shared());
        }
        let from = ReadFrom {
            manifest: r,
            blobs: blobs.into_keys().collect(),
        };
        Poll::Ready(Some((tree.finish(), from)))
    }

    /// True if one of `blobs` (hashes) was found missing this boot.
    pub(super) fn lost_any(&self, blobs: &[Vec<u8>]) -> bool {
        let lost = self.lost.borrow();
        !lost.is_empty() && blobs.iter().any(|b| lost.contains(b))
    }
}

impl Cache {
    /// Stores the parts used since it last did
    /// ([`keep`](purebin_run::Engine::keep)). True if there were any.
    pub(super) fn keep_used(&self) -> bool {
        let used = mem::take(&mut *self.to_keep.borrow_mut());
        for (output, path, what) in &used {
            self.keep_part(output, path, *what);
        }
        !used.is_empty()
    }

    /// Stores the part at `path` of `output`
    /// ([`keep`](purebin_run::Engine::keep)).
    fn keep_part(&self, output: &Tree, path: &[u8], what: Use) {
        // Of a hit whose contents nothing asked for, the part was read by its
        // records.
        if !output.is_here() {
            return;
        }
        // Lost, it's stored once it's made again ([`Again::made`]). Made
        // again, what was read of it may still be in a blob that's gone.
        let made = self.trees.borrow().get(&output.hash()).cloned();
        let from = made.as_ref().and_then(|t| t.from.get());
        if from.is_some_and(|f| self.lost_any(&f.blobs)) {
            return;
        }
        let made = made
            .filter(|t| t.from.get().is_none())
            .and_then(|t| t.here());
        let output = made.as_ref().unwrap_or(output);
        let part = output.at(path);
        if what == Use::Contents
            && part.hash() != Tree::empty().hash()
            && let Err(e) = self.put_contents(&part, output, path)
        {
            purebin_machine::klog!("cache: an output's contents can't be stored: {e:?}");
            return;
        }
        if !path.is_empty() {
            self.keep_hash(&output.hash(), path, &part.hash());
        }
    }

    /// Stores the `(hash, path)` record that the tree at `path` of the one
    /// whose hash is `whole` has hash `part`, unless the host has it.
    /// Where nothing is, that's an empty directory's.
    fn keep_hash(&self, whole: &[u8; 32], path: &[u8], part: &[u8; 32]) {
        let key = at_key(whole, path);
        if self.kept_at.borrow_mut().insert(key.clone()) {
            self.put(b"ac", &key, [hex(part).as_bytes(), b"\n"].concat());
        }
    }
}

impl Cache {
    /// The tree stored under `hash`, read when something asks for its
    /// contents unless it was.
    pub(super) fn stored(&'static self, hash: [u8; 32]) -> Rc<StoredTree> {
        let mut trees = self.trees.borrow_mut();
        trees
            .entry(hash)
            .or_insert_with(|| Rc::new(StoredTree::to_read(self, hash)))
            .clone()
    }

    /// Puts a tree that is here in its place.
    pub(super) fn put_stored(&self, tree: StoredTree) {
        let _ = tree.contents.clone().now_or_never(); // here from now on
        let last = self
            .trees
            .borrow_mut()
            .insert(tree.again.hash(), Rc::new(tree));
        if last.is_some_and(|t| t.given_up()) {
            fs::replaced_lost();
        }
    }

    /// What `read` finds with a lookup of its own, called again each time
    /// the host answered.
    fn reading<T>(
        &'static self,
        mut read: impl FnMut(&Rc<Lookup>) -> Poll<T>,
    ) -> impl Future<Output = T> {
        let mut lookup = None;
        poll_fn(move |cx| {
            let l = lookup.get_or_insert_with(|| self.lookup());
            *l.waker.borrow_mut() = Some(cx.waker().clone());
            // Nothing new can come while it asks the host. Every run that
            // waits for it asks at every scheduler step, and computing the
            // answer goes through the whole manifest read so far.
            if l.asking() {
                return Poll::Pending;
            }
            read(l)
        })
    }

    /// The tree at `path` (normalized) of `whole`, once its hash is known:
    /// from its `(hash, path)` record
    /// ([`keep`](purebin_run::Engine::keep)), one read and no contents, or
    /// else from `whole`'s contents, and recorded for the next boot. Its
    /// contents are those stored under its own hash, or else cut from
    /// `whole`'s.
    async fn stored_part(
        &'static self,
        whole: Rc<StoredTree>,
        path: Vec<u8>,
    ) -> Result<Tree, Lost> {
        let cut = {
            let (whole, path) = (whole.clone(), path.clone());
            async move || whole.contents.clone().await?.part(&path).await
        };
        let key = at_key(&whole.again.hash(), &path);
        let record = self.reading(|l| l.record(&key)).await;
        let Some(hash) = record.and_then(|r| unhex(r.trim_ascii())) else {
            let part = cut().await?;
            self.keep_hash(&whole.again.hash(), &path, &part.hash());
            return Ok(part);
        };
        self.kept_at.borrow_mut().insert(key);
        if hash == Tree::empty().hash() {
            return Ok(Tree::empty()); // the hash says it all
        }
        let own = self.stored(hash);
        own.again.made_by(Maker::Part(whole.clone(), path.clone()));
        let contents = async move {
            match own.contents.clone().await {
                Ok(tree) if !own.again.gave_up.get() => Ok(tree),
                // Not stored on its own, or it lost something.
                _ => cut().await,
            }
        };
        Ok(Tree::stored_in_parts(
            hash,
            contents.boxed_local().shared(),
            move |p| self.part_of(&whole, [&path, &b"/"[..], p].concat()),
        ))
    }

    fn part_of(&'static self, whole: &Rc<StoredTree>, path: Vec<u8>) -> Fetch<Tree> {
        self.stored_part(whole.clone(), path).boxed_local().shared()
    }
}

/// What makes a stored tree again when the host lost some of it: a run
/// with that output ([`Run::make_again`]), or, for a part of a stored
/// tree, what makes that one. Whoever waits for what is lost, a blob's
/// files or the tree's contents, waits for it and takes them from what it
/// made, found by their hash ([`made`](Self::made)).
pub(super) struct Again {
    cache: &'static Cache,
    pub(super) hash: Cell<[u8; 32]>,
    makers: RefCell<BTreeMap<usize, Maker>>,
    /// True once something of the tree couldn't be had that way either, or
    /// of a part of it.
    gave_up: Cell<bool>,
}

#[derive(Clone)]
pub(super) enum Maker {
    Run(&'static Run),
    /// The tree at a path of another.
    Part(Rc<StoredTree>, Vec<u8>),
}

impl Again {
    pub(super) fn new(cache: &'static Cache) -> Rc<Again> {
        Rc::new(Again {
            cache,
            hash: Cell::new([0; 32]),
            makers: RefCell::default(),
            gave_up: Cell::new(false),
        })
    }

    fn hash(&self) -> [u8; 32] {
        self.hash.get()
    }

    pub(super) fn made_by(&self, maker: Maker) {
        let at = match &maker {
            Maker::Run(run) => ptr::from_ref(*run) as usize,
            Maker::Part(whole, _) => Rc::as_ptr(whole) as usize,
        };
        self.makers.borrow_mut().insert(at, maker);
    }

    /// True if no run is known to have it as its output.
    fn only_a_part(&self) -> bool {
        let makers = self.makers.borrow();
        !makers.values().any(|m| matches!(m, Maker::Run(_)))
    }

    /// The tree made again, all of it here; another one if what made it
    /// makes something else now, which may still hold what's wanted. If
    /// it's the same, its contents are stored again, as they were used.
    fn made(self: Rc<Self>) -> LocalBoxFuture<'static, Result<Tree, Lost>> {
        async move {
            let hash = self.hash();
            // Since it was lost, perhaps.
            let there = self.cache.trees.borrow().get(&hash).cloned();
            let there = there.filter(|t| t.from.get().is_none());
            let tree = match there.and_then(|t| t.here()) {
                Some(tree) => tree,
                None => self.make().await?,
            };
            if tree.hash() == hash
                && let Err(e) = self.cache.put_contents(&tree, &tree, b"")
            {
                purebin_machine::klog!("cache: a tree made again can't be stored: {e:?}");
            }
            Ok(tree)
        }
        .boxed_local()
    }

    async fn make(&self) -> Result<Tree, Lost> {
        let makers: Vec<Maker> = self.makers.borrow().values().cloned().collect();
        for maker in makers {
            let made = match maker {
                Maker::Run(run) => match run.make_again(&self.hash()) {
                    Some(made) => made.await,
                    None => continue, // its output is another now
                },
                Maker::Part(whole, path) => match whole.again.clone().made().await {
                    Ok(whole) => whole.part(&path).await,
                    lost => lost,
                },
            };
            if made.is_ok() {
                return made;
            }
        }
        Err(Lost)
    }

    /// Nothing made again holds what was wanted, so nor does a tree that
    /// this is a part of.
    fn give_up(&self) -> Lost {
        self.gave_up.set(true);
        for maker in self.makers.borrow().values() {
            if let Maker::Part(whole, _) = maker {
                whole.again.give_up();
            }
        }
        Lost
    }
}

/// A tree stored under its hash ([`Cache::trees`]).
pub(super) struct StoredTree {
    pub(super) again: Rc<Again>,
    contents: Fetch<Tree>,
    /// Where they were read from, once they are. None if a run stored them:
    /// their bytes are here.
    from: Rc<OnceCell<ReadFrom>>,
}

/// Where the cache read a tree from: its manifest, and the blobs its files
/// are in.
pub(super) struct ReadFrom {
    manifest: Ref,
    blobs: Vec<Vec<u8>>,
}

impl StoredTree {
    pub(super) fn new(
        again: Rc<Again>,
        contents: impl Future<Output = Result<Tree, Lost>> + 'static,
        from: Rc<OnceCell<ReadFrom>>,
    ) -> StoredTree {
        StoredTree {
            again,
            contents: contents.boxed_local().shared(),
            from,
        }
    }

    /// One whose contents are read when something asks.
    fn to_read(cache: &'static Cache, hash: [u8; 32]) -> StoredTree {
        let from = Rc::new(OnceCell::new());
        let read_from = from.clone();
        let again = Again::new(cache);
        again.hash.set(hash);
        let of = again.clone();
        let contents = async move {
            if hash == Tree::empty().hash() {
                return Ok(Tree::empty()); // not stored: the hash says it all
            }
            let read = cache.reading(|l| cache.contents(l, &of));
            let Some((tree, from)) = read.await else {
                if of.only_a_part() {
                    return Err(Lost); // it's cut from the whole (`stored_part`)
                }
                return match of.clone().made().await {
                    Ok(tree) if tree.hash() == hash => Ok(tree),
                    _ => Err(of.give_up()),
                };
            };
            let _ = read_from.set(from);
            cache.loaded.set(cache.loaded.get() + 1);
            Ok(tree)
        };
        StoredTree::new(again, contents, from)
    }

    /// Its tree, and the trees at its paths by their records.
    pub(super) fn tree(self: Rc<Self>) -> Tree {
        Tree::stored_in_parts(self.again.hash(), self.contents.clone(), move |path| {
            self.again.cache.part_of(&self, path.to_vec())
        })
    }

    /// True once its contents can't be had, or something of them.
    pub(super) fn given_up(&self) -> bool {
        self.again.gave_up.get() || matches!(self.contents.peek(), Some(Err(Lost)))
    }

    /// It, if its contents are here.
    fn here(&self) -> Option<Tree> {
        self.contents.peek().and_then(|t| t.clone().ok())
    }
}

/// The key of a `(hash, path)` record in `ac`. The record holds the hash
/// of the tree at `path` (normalized) of the tree whose hash is `hash`.
fn at_key(hash: &[u8; 32], path: &[u8]) -> Vec<u8> {
    ac_key("at", [&hash[..], path])
}

/// The key in `ac` of the record of the contents of the tree whose hash
/// is `hash`.
fn contents_key(hash: &[u8; 32]) -> Vec<u8> {
    ac_key("contents", [&hash[..]])
}

/// A blob a stored tree's files are in, a file's own or a pack. Once read,
/// its files' parts are one block of frames, each ELF file on a page of
/// its own so that it can be mapped.
struct Blob {
    /// The tree, and what makes it again.
    again: Rc<Again>,
    r: Ref,
    /// Where each of its files is in it, and its bytes' SHA-256: a
    /// manifest's `p` line names the file and the place apart, so a wrong
    /// offset would be wrong bytes under the file's hash
    /// ([`files`](Self::files) checks).
    parts: RefCell<Vec<(Range<usize>, [u8; 32])>>,
}

/// A blob's files' bytes, to come ([`Blob::load`]). If it's missing or
/// damaged, those that were made again, or [`Lost`] if nothing was.
type BlobBytes = Shared<LocalBoxFuture<'static, Result<Rc<[Option<Bytes>]>, Lost>>>;

impl Blob {
    /// Its files' bytes: once a file is opened, read by a lookup of its
    /// own.
    fn load(self: Rc<Self>) -> BlobBytes {
        async move {
            let cache = self.again.cache;
            let evicted = cache.evicted.borrow().contains(&self.r.hash);
            let data = cache.reading(|l| {
                l.on_demand.set(true);
                l.take(&self.r)
            });
            let data = if evicted { None } else { data.await };
            if let Some(files) = self.files(data.as_deref()) {
                return Ok(files.into_iter().map(Some).collect());
            }
            let Ok(tree) = self.again.clone().made().await else {
                return Err(self.again.give_up());
            };
            let shas: Vec<[u8; 32]> = self.parts.borrow().iter().map(|(_, sha)| *sha).collect();
            let found = tree.bytes_by_hash(&shas.iter().copied().collect());
            if shas.iter().any(|sha| !found.contains_key(sha)) {
                self.again.give_up();
            }
            Ok(shas.iter().map(|sha| found.get(sha).cloned()).collect())
        }
        .boxed_local()
        .shared()
    }

    /// Its files' bytes from `data`, the blob read (checked against its
    /// hash), or `None` if it's missing or a file's part of it doesn't
    /// have the file's hash. Then none of its files can be had from it, and
    /// it's recorded lost: never a wrong byte. A part that is the whole
    /// blob under the blob's own hash (an `f` line) isn't hashed again.
    fn files(&self, data: Option<&[u8]>) -> Option<Vec<Bytes>> {
        let parts = self.parts.borrow();
        let own = unhex(&self.r.hash);
        let ok = |d: &[u8], (at, sha): &(Range<usize>, [u8; 32])| {
            at.end <= d.len()
                && (*at == (0..d.len()) && own == Some(*sha) || sha256(&d[at.clone()]) == *sha)
        };
        let got = data
            .filter(|d| parts.iter().all(|p| ok(d, p)))
            .and_then(|d| {
                Bytes::pack(
                    &parts
                        .iter()
                        .map(|(at, _)| &d[at.clone()])
                        .collect::<Vec<_>>(),
                )
            });
        if got.is_none() {
            purebin_machine::klog!(
                "cache: blob {} missing or damaged: its files can't be read",
                String::from_utf8_lossy(&self.r.hash)
            );
            let lost = &self.again.cache.lost;
            lost.borrow_mut().insert(self.r.hash.clone());
        }
        got
    }
}
