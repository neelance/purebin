//! The layer a program writes in ([`Files`]): one [`Ram`] over the root
//! and every mount that isn't a kernel service or a writable file system
//! of its own (see [`Files::mount`]), empty at each run's start.
//!
//! A path is looked up in the layer first: an entry there is the
//! program's own (made, or copied up from below), a whiteout says the
//! path below is deleted, and a directory made where a whiteout was is
//! opaque (nothing below it shows through). Otherwise the path is
//! looked up below, in the file system mounted there, and the read is
//! recorded as an input read ([`Reads`](super::Reads)); reads the layer
//! answers aren't.
//!
//! Changing something below copies it up first: a file opened for
//! writing or truncated (its bytes shared until written), its parent
//! directories, a file renamed. Copies keep their `st_dev` and `st_ino`,
//! so a program comparing them sees the same file. Deleting something
//! below leaves a whiteout; a directory's listing merges the layer's
//! entries with those below that it doesn't cover. Below never changes.
//!
//! A run's output is taken from the program's view when it ends
//! ([`Files::output_tree`]): a filter says, path by path, what of it to keep
//! (by default what the run wrote, but under `/tmp`:
//! [`written_except_tmp`]); what's deleted is simply not there, so an
//! output tree never has whiteouts.
//!
//! Shortcuts: renaming a directory that has entries below is `EXDEV`
//! (as overlayfs without `redirect_dir`: programs copy instead); a
//! merged listing is taken when the directory is opened.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use super::ram::{CopyUp, Layered};
use super::{Access, FileSystem, Files, Path, Ram, Tree, TreeBuilder, Walked, is_dir, is_link};
use crate::fd::{OpenFile, Stat};
use purebin_machine::syscall::{Ctx, Errno};

/// What the output filter is asked about a path of the program's view
/// ([`Files::output_tree`]).
#[derive(Clone, Copy, Debug)]
pub struct OutputEntry {
    /// The run made or changed it; for a directory, made it or anything
    /// in it.
    pub written: bool,
    pub dir: bool,
}

/// The default output filter: what the run wrote, but under `/tmp`.
pub fn written_except_tmp(path: &[u8], e: OutputEntry) -> bool {
    e.written && path != b"/tmp" && !path.starts_with(b"/tmp/")
}

/// An output filter: what the run wrote under `dirs` (absolute), and the
/// directories on the way there.
pub fn written_under(dirs: &'static [&'static str]) -> impl Fn(&[u8], OutputEntry) -> bool + 'static {
    move |path, e| e.written && dirs.iter().any(|d| within(d.as_bytes(), path) || e.dir && within(path, d.as_bytes()))
}

/// A tool's output filter ([`Tool::keep`](crate::run::Tool::keep)):
/// everything under `dirs` in its view, written or not (what it read of
/// its input there included). For runs that change a tree a step at a
/// time, each one's input there the last one's output (commands on one
/// repository).
pub fn under(dirs: &'static [&'static str]) -> impl Fn(&[u8], OutputEntry) -> bool + 'static {
    move |path, e| dirs.iter().any(|d| within(d.as_bytes(), path) || e.dir && within(path, d.as_bytes()))
}

/// True if absolute path `inner` is `outer` or under it.
pub(super) fn within(outer: &[u8], inner: &[u8]) -> bool {
    outer == b"/" || inner == outer || inner.starts_with(outer) && inner.get(outer.len()) == Some(&b'/')
}

/// What a write to an existing file changes ([`Files::for_write`]).
pub(super) enum Written {
    /// The layer's node.
    Layer(usize),
    /// A file of a file system written in place (`/dev/null`).
    InPlace(&'static dyn FileSystem, usize),
}

/// How a mount is under the layer ([`Files::mount`]).
#[derive(Clone, Copy)]
pub(super) struct Under {
    /// The layer covers it: writes go to the layer.
    pub(super) overlaid: bool,
    /// Writes fail with `EROFS` ([`Files::mount_read_only`]).
    pub(super) read_only: bool,
}

/// A path resolved in the merged view: the file system and its path for
/// it (the layer's: the whole path), and the node or why there's none.
pub(super) struct Resolved {
    pub(super) fs: &'static dyn FileSystem,
    pub(super) rel: Path,
    pub(super) node: Result<usize, Errno>,
    pub(super) under: Under,
}

impl Files {
    /// The layer the program writes in.
    pub(super) fn layer(&self) -> &'static Ram {
        self.layer.get().expect("Files: the root is mounted first")
    }

    fn is_layer(&self, fs: &dyn FileSystem) -> bool {
        core::ptr::addr_eq(fs as *const dyn FileSystem, self.layer() as *const Ram)
    }

    /// Looks up `p` (normalized, links resolved up to it): in the layer
    /// first, if it covers the mount there, else below (a recorded read).
    pub(super) fn resolve(&self, p: &[u8]) -> Result<Resolved, Errno> {
        let (fs, rel, under) = self.mount_at(p)?;
        if under.overlaid {
            let layer = self.layer();
            let hit = match layer.at(p) {
                Layered::Entry(node) => Some(Ok(node)),
                Layered::Whiteout => Some(Err(Errno::ENOENT)),
                Layered::Absent if layer.hidden(p) => Some(Err(Errno::ENOENT)),
                Layered::Absent => None,
            };
            if let Some(node) = hit {
                return Ok(Resolved { fs: layer, rel: Path::parse(p)?, node, under });
            }
        }
        let node = fs.lookup(rel.as_bytes());
        if let Some(r) = self.reads(fs) {
            r.looked_up(rel.as_bytes(), node);
        }
        Ok(Resolved { fs, rel, node, under })
    }

    /// What shows through the layer at `p` (normalized) from below, if
    /// anything: the file system, its node and its path there. Not a
    /// recorded read (the caller's walk recorded it).
    fn below(&self, p: &[u8]) -> Option<(&'static dyn FileSystem, usize, Path)> {
        let (fs, rel, under) = self.mount_at(p).ok()?;
        let layer = self.layer();
        if !under.overlaid || layer.hidden(p) || matches!(layer.at(p), Layered::Whiteout) {
            return None;
        }
        let node = fs.lookup(rel.as_bytes()).ok()?;
        Some((fs, node, rel))
    }

    /// Copies the directories above `p` (normalized) up into the layer.
    fn copy_up_parents(&self, p: &[u8]) {
        let layer = self.layer();
        for (i, _) in p.iter().enumerate().filter(|&(_, &b)| b == b'/') {
            let dir = &p[..i];
            if let Layered::Entry(_) = layer.at(dir) {
                continue;
            }
            match self.below(dir) {
                Some((fs, node, _)) => {
                    let st = fs.stat(node);
                    layer.copy_up(dir, CopyUp::Dir, (st.dev, st.ino), st.mtime as u64);
                }
                None => {
                    let _ = layer.mkdir(dir);
                }
            }
        }
    }

    /// The layer's node for `p` (normalized), copying it up from below if
    /// it isn't there yet.
    fn copy_up(&self, p: &[u8]) -> Result<usize, Errno> {
        if let Layered::Entry(node) = self.layer().at(p) {
            return Ok(node);
        }
        let (fs, node, _) = self.below(p).ok_or(Errno::ENOENT)?;
        let st = fs.stat(node);
        let item = if let Some(target) = fs.readlink(node) {
            CopyUp::Link(target)
        } else if is_dir(&st) {
            CopyUp::Dir
        } else {
            CopyUp::File { data: fs.contents(node).ok_or(Errno::EIO)?, exec: st.mode & 0o111 != 0 }
        };
        self.copy_up_parents(p);
        Ok(self.layer().copy_up(p, item, (st.dev, st.ino), st.mtime as u64))
    }

    /// Where a new entry at walked path `w` goes: its path in the layer
    /// (its parent directories copied up). Nothing new goes into a file
    /// system mounted that isn't under the layer (`/dev`): `EROFS`.
    pub(super) fn writable(&self, w: &Walked) -> Result<Path, Errno> {
        if w.under.read_only || !w.under.overlaid {
            return Err(Errno::EROFS);
        }
        self.copy_up_parents(w.full.as_bytes());
        Ok(w.full.clone())
    }

    /// The file system and node to write for `node` at walked path `w`:
    /// the layer's (copied up from below first), or, not under the
    /// layer, the file itself (`/dev/null`: [`Written::InPlace`]).
    pub(super) fn for_write(&self, w: &Walked, node: usize) -> Result<Written, Errno> {
        if w.under.read_only {
            return Err(Errno::EROFS);
        }
        if !w.under.overlaid {
            return Ok(Written::InPlace(w.fs, node));
        }
        if self.is_layer(w.fs) {
            return Ok(Written::Layer(node));
        }
        Ok(Written::Layer(self.copy_up(w.full.as_bytes())?))
    }

    /// Makes a directory at walked path `w` (nothing there); opaque where
    /// a whiteout was.
    pub(super) fn mkdir_at(&self, w: &Walked) -> Result<(), Errno> {
        let was_deleted = w.under.overlaid && matches!(self.layer().at(w.full.as_bytes()), Layered::Whiteout);
        let p = self.writable(w)?;
        let node = self.layer().mkdir(p.as_bytes())?;
        if was_deleted {
            self.layer().set_opaque(node);
        }
        Ok(())
    }

    /// Removes the file (or with `dir` the empty directory) at walked
    /// path `w`: from the layer, and a whiteout if there's one below.
    pub(super) fn remove(&self, w: &Walked, dir: bool) -> Result<(), Errno> {
        if w.under.read_only || !w.under.overlaid {
            return Err(Errno::EROFS);
        }
        let p = w.full.as_bytes();
        if dir && !self.listing(p)?.is_empty() {
            return Err(Errno::ENOTEMPTY);
        }
        let layer = self.layer();
        let below = self.below(p).is_some();
        if let Layered::Entry(_) = layer.at(p) {
            if dir { layer.rmdir(p)? } else { layer.unlink(p)? }
        }
        if below {
            self.copy_up_parents(p);
            layer.whiteout(p);
        }
        Ok(())
    }

    /// Renames walked path `from` (it exists) to walked path `to`: within
    /// one mount (across mounts is `EXDEV`, as on Linux, even though both
    /// are written in the one layer).
    pub(super) fn rename(&self, ctx: &mut Ctx, from: &Walked, to: &Walked) -> Result<(), Errno> {
        let mount = |w: &Walked| self.mount_at(w.full.as_bytes()).map(|(fs, ..)| fs as *const dyn FileSystem);
        if !core::ptr::addr_eq(mount(from)?, mount(to)?) {
            return Err(Errno::EXDEV);
        }
        if from.under.read_only || !from.under.overlaid {
            return Err(Errno::EROFS);
        }
        let (f, t) = (from.full.as_bytes(), to.full.as_bytes());
        if f == t {
            return Ok(());
        }
        let layer = self.layer();
        let below = self.below(f).is_some();
        let node = from.node.ok_or(Errno::ENOENT)?;
        if is_dir(&from.fs.stat(node)) && below {
            return Err(Errno::EXDEV);
        }
        if let Some(target) = to.node
            && is_dir(&to.fs.stat(target))
        {
            return Err(Errno::EISDIR);
        }
        self.copy_up(f)?;
        self.copy_up_parents(t);
        layer.rename(ctx, f, t)?;
        if below {
            layer.whiteout(f);
        }
        Ok(())
    }

    /// The entries of directory `p` (normalized) as the program sees
    /// them: the layer's, and those below it doesn't cover. Their names,
    /// file systems and nodes.
    pub(super) fn listing(&self, p: &[u8]) -> Result<Vec<(Vec<u8>, &'static dyn FileSystem, usize)>, Errno> {
        let r = self.resolve(p)?;
        let node = r.node?;
        let mut out: Vec<(Vec<u8>, &'static dyn FileSystem, usize)> = r.fs.children(node).into_iter().map(|(name, c)| (name, r.fs, c)).collect();
        if let Some((fs, under, _)) = self.shows_through(&r, node, p) {
            let layer = self.layer();
            for (name, c) in fs.children(under) {
                if matches!(layer.at(&join(p, &name)), Layered::Absent) {
                    out.push((name, fs, c));
                }
            }
        }
        self.add_mounts(p, &mut out);
        Ok(out)
    }

    /// Adds to the entries `out` of directory `p` (normalized) what's
    /// mounted right under it, in place of what has its name.
    fn add_mounts(&self, p: &[u8], out: &mut Vec<(Vec<u8>, &'static dyn FileSystem, usize)>) {
        for m in self.mounts.borrow().iter() {
            let at = m.at.as_bytes();
            let Some(name) = (match at.iter().rposition(|&b| b == b'/') {
                Some(i) if &at[..i] == p => Some(&at[i + 1..]),
                None if p.is_empty() && !at.is_empty() => Some(at),
                _ => None,
            }) else {
                continue;
            };
            let Ok(node) = m.fs.lookup(b"") else { continue };
            out.retain(|(n, ..)| n != name);
            out.push((name.to_vec(), m.fs, node));
        }
    }

    /// The program's view as an output: what `keep` keeps of it, path by
    /// path (see [`OutputEntry`]; a directory it doesn't keep goes with
    /// everything in it; asked about a directory as if unwritten, its
    /// false means nothing unwritten in it is kept). A directory the run made is kept even if empty,
    /// any other only with something in it, or whole if `keep` keeps it
    /// and the run wrote nothing in it (the input's subtree, shared: not
    /// walked, nothing read of a snapshot below). Only what's
    /// under the layer: what's written in place isn't (`/dev`). What it
    /// takes of an input unwritten (a subtree, a file, a link) the run
    /// depends on: a read of it, by its hash in the input's tree
    /// ([`Reads`](super::Reads)), so a result reused has the same.
    pub fn output_tree(&self, keep: &dyn Fn(&[u8], OutputEntry) -> bool) -> Tree {
        let mut b = TreeBuilder::new();
        self.collect(b"", keep, &mut b);
        b.finish()
    }

    /// What `keep` keeps in directory `dir` (normalized) into `b`; true
    /// if anything. What's below the layer there is looked at only if
    /// `keep` keeps the directory as if the run hadn't written it: else it
    /// can't keep anything unwritten in it (and a snapshot below isn't
    /// listed for nothing).
    fn collect(&self, dir: &[u8], keep: &dyn Fn(&[u8], OutputEntry) -> bool, b: &mut TreeBuilder) -> bool {
        let layer = self.layer();
        let mut any = false;
        let below = keep(&[&b"/"[..], dir].concat(), OutputEntry { written: false, dir: true });
        for (name, fs, node) in self.entries(dir, below) {
            let p = join(dir, &name);
            let Ok((_, _, under)) = self.mount_at(&p) else { continue };
            if !under.overlaid {
                continue; // written in place
            }
            let abs = [&b"/"[..], &p].concat();
            let at = String::from_utf8_lossy(&abs);
            let layered = match layer.at(&p) {
                Layered::Entry(n) => Some(n),
                _ => None,
            };
            let st = fs.stat(node);
            if !keep(&abs, OutputEntry { written: layered.is_some(), dir: is_dir(&st) }) {
                continue;
            }
            if is_dir(&st) {
                if layered.is_none() && !self.mounts.borrow().iter().any(|m| m.at.as_bytes().starts_with(&p) && m.at.as_bytes().get(p.len()) == Some(&b'/')) {
                    // Nothing written in it: the input's, shared.
                    if let Some(t) = self.input_tree(&p) {
                        b.tree(&at, t);
                        self.kept_from_input(&p);
                        any = true;
                    }
                    continue;
                }
                let made = layered.is_some_and(|n| layer.made(n));
                let below = self.collect(&p, keep, b);
                if made && !below {
                    b.dir(&at);
                }
                any |= made || below;
            } else if let Some(target) = fs.readlink(node) {
                b.symlink(&at, &target);
                if layered.is_none() {
                    self.kept_from_input(&p);
                }
                any = true;
            } else {
                if layered.is_none() {
                    self.kept_from_input(&p);
                    // The input's file, shared: its bytes needn't be here
                    // (a cache hit's, fetched when opened).
                    if self.input_entry(&p, &at, b) {
                        any = true;
                        continue;
                    }
                }
                let bytes = fs.contents(node).or_else(|| super::read_all(fs, node).ok().and_then(|d| purebin_machine::Bytes::copy_of(&d))).unwrap_or(purebin_machine::Bytes::EMPTY);
                b.file_bytes(&at, bytes, st.mode & 0o111 != 0);
                any = true;
            }
        }
        any
    }

    /// The output keeps what's at `p` (normalized) in an input, unwritten:
    /// recorded as a read of it.
    fn kept_from_input(&self, p: &[u8]) {
        let (fs, at) = self.with_mount_at(p, |m| (m.fs, m.at.as_bytes().len()));
        let rel = p[at..].strip_prefix(b"/").unwrap_or(&p[at..]);
        if let Some(reads) = self.reads(fs) {
            reads.kept(rel);
        }
    }

    /// The entries of directory `p` (normalized) in the program's view,
    /// as [`listing`](Self::listing), without recording reads; with
    /// `below`, also those below the layer.
    fn entries(&self, p: &[u8], below: bool) -> Vec<(Vec<u8>, &'static dyn FileSystem, usize)> {
        let layer = self.layer();
        let mut out: Vec<(Vec<u8>, &'static dyn FileSystem, usize)> = Vec::new();
        let mut through = below;
        if let Layered::Entry(node) = layer.at(p) {
            out.extend(layer.children(node).into_iter().map(|(name, c)| (name, layer as &'static dyn FileSystem, c)));
            through &= !layer.is_opaque(node);
        }
        if through && let Some((fs, node, _)) = self.below(p).filter(|(fs, n, _)| is_dir(&fs.stat(*n))) {
            for (name, c) in fs.children(node) {
                if matches!(layer.at(&join(p, &name)), Layered::Absent) {
                    out.push((name, fs, c));
                }
            }
        }
        if below {
            self.add_mounts(p, &mut out);
        }
        out
    }

    /// For a layer's directory (`node` at `p`), the directory below it
    /// whose entries show through, if any: file system, node, its path.
    fn shows_through(&self, r: &Resolved, node: usize, p: &[u8]) -> Option<(&'static dyn FileSystem, usize, Path)> {
        if !r.under.overlaid || !self.is_layer(r.fs) || self.layer().is_opaque(node) {
            return None;
        }
        self.below(p).filter(|(fs, n, _)| is_dir(&fs.stat(*n)))
    }

    /// Opens directory `node` at walked path `w` for listing: a layer's
    /// directory with one below it lists both (and reads the one below).
    pub(super) fn open_dir(&self, w: &Walked, node: usize) -> Result<Option<Rc<dyn OpenFile>>, Errno> {
        let p = w.full.as_bytes();
        let r = Resolved { fs: w.fs, rel: w.rel.clone(), node: Ok(node), under: w.under };
        let Some((fs, under, rel)) = self.shows_through(&r, node, p) else { return Ok(None) };
        if let Some(reads) = self.reads(fs) {
            reads.opened(rel.as_bytes(), under, &fs.open(under, Access::READ)?);
        }
        let entries = self
            .listing(p)?
            .into_iter()
            .map(|(name, fs, c)| {
                let st = fs.stat(c);
                let dtype = if is_link(&st) { super::DT_LNK } else if is_dir(&st) { super::DT_DIR } else { super::DT_REG };
                (st.ino, dtype, name)
            })
            .collect();
        let parent = p.iter().rposition(|&b| b == b'/').map_or(&p[..0], |i| &p[..i]);
        let dotdot = self.lookup(&[b"/", parent].concat()).map_or(0, |(fs, n)| fs.stat(n).ino);
        Ok(Some(Rc::new(Listing { stat: w.fs.stat(node), dotdot, entries, path: p.to_vec() })))
    }
}

/// `p/name` (normalized).
fn join(p: &[u8], name: &[u8]) -> Vec<u8> {
    if p.is_empty() { name.to_vec() } else { [p, b"/", name].concat() }
}

/// A merged directory, opened: its entries as they were at the open.
struct Listing {
    stat: Stat,
    dotdot: u64,
    entries: Vec<(u64, u8, Vec<u8>)>,
    path: Vec<u8>,
}

impl OpenFile for Listing {
    fn stat(&self) -> Stat {
        self.stat
    }

    fn read(&self, _buf: &mut [u8], _off: usize) -> Result<usize, Errno> {
        Err(Errno::EISDIR)
    }

    fn seekable(&self) -> bool {
        true
    }

    fn getdents(&self, out: &mut [u8], pos: usize) -> Result<(usize, usize), Errno> {
        super::put_listing(out, pos, self.stat.ino, self.dotdot, |i| self.entries.get(i).map(|(ino, t, name)| (*ino, *t, &name[..])))
    }

    fn path(&self) -> Option<Vec<u8>> {
        Some(self.path.clone())
    }
}
