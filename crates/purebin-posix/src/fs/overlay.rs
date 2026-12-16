//! The layer a program writes in: one [`Ram`] over the root and every
//! mount that isn't a kernel service or a writable file system of its
//! own ([`Files::mount`]), empty at each run's start.
//!
//! A path is looked up in the layer first. An entry there is the
//! program's own, made or copied up from below. A whiteout says the path
//! below is deleted. A directory made where a whiteout was is opaque:
//! nothing below it shows through. Otherwise the path is looked up below,
//! in the file system mounted there, and the read is recorded as an input
//! read ([`Reads`](super::Reads)); reads the layer answers aren't.
//!
//! Changing something below copies it up first: a file opened for
//! writing or truncated (its bytes shared until written), its parent
//! directories, a file renamed. Copies keep their `st_dev` and `st_ino`,
//! and what a copy keeps of an input (a file's contents, a link's target)
//! is a recorded read.
//! Deleting something below leaves a whiteout. A directory's listing
//! merges the layer's entries with those below that it doesn't cover and
//! what's mounted right under it.
//! Below never changes.
//!
//! A run's output ([`Files::output_tree`]) is what it wrote, except under
//! `/tmp`, its scratch space. It has no deletions, so an input with the
//! output [overlaid](Tree::overlay) on it still has what the run deleted
//! ([`Files::deleted_inputs`] names it).
//!
//! Shortcuts: renaming a directory that has entries below is `EXDEV`, as
//! in overlayfs without `redirect_dir` (programs copy instead). A
//! directory's listing is taken when it's opened.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr;

use purebin_machine::syscall::{Ctx, Errno};

use super::ram::{CopyUp, Layered};
use super::{
    Access, FileSystem, Files, Miss, Path, Ram, Stopped, Tree, TreeBuilder, Walked, is_dir,
    is_link, join, name_of, parent, under,
};
use crate::fd::{OpenFile, Stat};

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
    /// The layer covers it, so writes go to the layer.
    pub(super) overlaid: bool,
    /// Writes fail with `EROFS` ([`Files::mount_read_only`]).
    pub(super) read_only: bool,
}

/// A path resolved in the merged view: the file system, the path in it
/// (the whole path for the layer), and the node or why there's none.
pub(super) struct Resolved {
    pub(super) fs: &'static dyn FileSystem,
    pub(super) rel: Path,
    pub(super) node: Result<usize, Errno>,
    pub(super) under: Under,
}

/// What is below the layer at a path: the file system, its node and its
/// path there.
type Below = (&'static dyn FileSystem, usize, Path);

/// The node at `rel` of `fs`, or why there's none. `p` is the whole path,
/// for who waits for what isn't here.
fn look_in(
    fs: &'static dyn FileSystem,
    rel: &Path,
    p: &[u8],
) -> Result<Result<usize, Errno>, Stopped> {
    match fs.lookup(rel.as_bytes()) {
        Ok(node) => Ok(Ok(node)),
        Err(Miss::Errno(e)) => Ok(Err(e)),
        Err(Miss::Contents(node)) => {
            let at = Path::parse(p)?;
            Err(Stopped::Contents { fs, node, at })
        }
    }
}

impl Files {
    pub(super) fn layer(&self) -> &'static Ram {
        self.layer.get().expect("Files: the root is mounted first")
    }

    fn is_layer(&self, fs: &dyn FileSystem) -> bool {
        ptr::addr_eq(fs as *const dyn FileSystem, self.layer() as *const Ram)
    }

    /// Looks up `p` (normalized, links resolved up to it) in the layer if
    /// it covers the mount there, else below as a recorded read.
    pub(super) fn resolve(&self, p: &[u8]) -> Result<Resolved, Stopped> {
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
                return Ok(Resolved {
                    fs: layer,
                    rel: Path::parse(p)?,
                    node,
                    under,
                });
            }
        }
        let node = look_in(fs, &rel, p)?;
        if let Some(r) = self.reads(fs) {
            r.looked_up(rel.as_bytes(), node);
        }
        Ok(Resolved {
            fs,
            rel,
            node,
            under,
        })
    }

    /// What shows through the layer at `p` (normalized) from below, if
    /// anything: the file system, its node and its path there. Not a
    /// recorded read: the caller's walk recorded it.
    fn below(&self, p: &[u8]) -> Result<Option<Below>, Stopped> {
        let (fs, rel, under) = self.mount_at(p)?;
        let layer = self.layer();
        if !under.overlaid || layer.hidden(p) || matches!(layer.at(p), Layered::Whiteout) {
            return Ok(None);
        }
        let node = look_in(fs, &rel, p)?;
        Ok(node.ok().map(|node| (fs, node, rel)))
    }

    /// Copies the directories above `p` (normalized) up into the layer.
    /// Done twice, it's as done once, so it may wait on the way
    /// ([`looking`](Files::looking)).
    fn copy_up_parents(&self, ctx: &mut Ctx<'_>, p: &[u8]) -> Result<(), Errno> {
        let layer = self.layer();
        for (i, _) in p.iter().enumerate().filter(|&(_, &b)| b == b'/') {
            let dir = &p[..i];
            if let Layered::Entry(_) = layer.at(dir) {
                continue;
            }
            match self.looking(ctx, || self.below(dir))? {
                Some((fs, node, _)) => {
                    let st = fs.stat(node);
                    layer.copy_up(dir, CopyUp::Dir, (st.dev, st.ino), st.mtime as u64);
                }
                None => {
                    let _ = layer.mkdir(dir);
                }
            }
        }
        Ok(())
    }

    /// The layer's node for `p` (normalized), copying it up from below if
    /// it isn't there yet. A file's bytes are waited for
    /// ([`wait_for`](Files::wait_for)). What the copy keeps of an input is
    /// a recorded read, the one every change through here records: a
    /// link's target, and a file's contents with `kept` (not when it's
    /// truncated to nothing).
    fn copy_up(&self, ctx: &mut Ctx<'_>, p: &[u8], kept: bool) -> Result<usize, Errno> {
        if let Layered::Entry(node) = self.layer().at(p) {
            return Ok(node);
        }
        let (fs, node, rel) = self.looking(ctx, || self.below(p))?.ok_or(Errno::ENOENT)?;
        let reads = self.reads(fs);
        let st = fs.stat(node);
        let item = if let Some(target) = fs.readlink(node) {
            if let Some(r) = reads {
                r.read_link(rel.as_bytes(), &target);
            }
            CopyUp::Link(target)
        } else if is_dir(&st) {
            CopyUp::Dir
        } else {
            self.wait_for(ctx, fs, node, p)?;
            if kept && let Some(r) = reads {
                r.opened(rel.as_bytes(), node, &fs.open(node, Access::READ)?);
            }
            CopyUp::File {
                data: fs.contents(node).ok_or(Errno::EIO)?,
            }
        };
        self.copy_up_parents(ctx, p)?;
        Ok(self
            .layer()
            .copy_up(p, item, (st.dev, st.ino), st.mtime as u64))
    }

    /// The path in the layer for a new entry at walked path `w`, its
    /// parent directories copied up. A file system mounted that isn't
    /// under the layer (`/dev`) takes nothing new: `EROFS`.
    pub(super) fn writable(&self, ctx: &mut Ctx<'_>, w: &Walked) -> Result<Path, Errno> {
        if w.under.read_only || !w.under.overlaid {
            return Err(Errno::EROFS);
        }
        self.copy_up_parents(ctx, w.full.as_bytes())?;
        Ok(w.full.clone())
    }

    /// What to write for `node` at walked path `w`: the layer's node,
    /// copied up from below first, or the file itself where the layer
    /// doesn't cover it (`/dev/null`). With `kept`, the write keeps the
    /// file's contents, which are then read ([`copy_up`](Self::copy_up)).
    pub(super) fn for_write(
        &self,
        ctx: &mut Ctx<'_>,
        w: &Walked,
        node: usize,
        kept: bool,
    ) -> Result<Written, Errno> {
        if w.under.read_only {
            return Err(Errno::EROFS);
        }
        if !w.under.overlaid {
            return Ok(Written::InPlace(w.fs, node));
        }
        if self.is_layer(w.fs) {
            return Ok(Written::Layer(node));
        }
        Ok(Written::Layer(self.copy_up(ctx, w.full.as_bytes(), kept)?))
    }

    /// Makes a directory at walked path `w`, where nothing is. It is
    /// opaque where a whiteout was.
    pub(super) fn mkdir_at(&self, ctx: &mut Ctx<'_>, w: &Walked) -> Result<(), Errno> {
        let was_deleted =
            w.under.overlaid && matches!(self.layer().at(w.full.as_bytes()), Layered::Whiteout);
        let p = self.writable(ctx, w)?;
        let node = self.layer().mkdir(p.as_bytes())?;
        if was_deleted {
            self.layer().set_opaque(node);
        }
        Ok(())
    }

    /// Removes the file, or with `dir` the empty directory, at walked
    /// path `w` from the layer, leaving a whiteout if there's one below.
    pub(super) fn remove(
        &self,
        ctx: &mut Ctx<'_>,
        w: &Walked,
        dir: bool,
    ) -> Result<(), Errno> {
        if w.under.read_only || !w.under.overlaid {
            return Err(Errno::EROFS);
        }
        let p = w.full.as_bytes();
        if dir && !self.looking(ctx, || self.entries(p, true))?.is_empty() {
            return Err(Errno::ENOTEMPTY);
        }
        let layer = self.layer();
        let below = self.looking(ctx, || self.below(p))?.is_some();
        if below {
            self.copy_up_parents(ctx, p)?;
        }
        if let Layered::Entry(_) = layer.at(p) {
            if dir {
                layer.rmdir(p)?
            } else {
                layer.unlink(p)?
            }
        }
        if below {
            layer.whiteout(p);
        }
        Ok(())
    }

    /// Renames walked path `from`, which exists, to walked path `to`.
    /// Across mounts it is `EXDEV`, as on Linux, even though both are
    /// written in the one layer.
    pub(super) fn rename(
        &self,
        ctx: &mut Ctx<'_>,
        from: &Walked,
        to: &Walked,
    ) -> Result<(), Errno> {
        let mount = |w: &Walked| {
            self.mount_at(w.full.as_bytes())
                .map(|(fs, ..)| fs as *const dyn FileSystem)
        };
        if !ptr::addr_eq(mount(from)?, mount(to)?) {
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
        let below = self.looking(ctx, || self.below(f))?.is_some();
        let node = from.node.ok_or(Errno::ENOENT)?;
        if is_dir(&from.fs.stat(node)) && below {
            return Err(Errno::EXDEV);
        }
        if let Some(target) = to.node
            && is_dir(&to.fs.stat(target))
        {
            return Err(Errno::EISDIR);
        }
        self.copy_up(ctx, f, true)?;
        self.copy_up_parents(ctx, t)?;
        layer.rename(ctx, f, t)?;
        if below {
            layer.whiteout(f);
        }
        Ok(())
    }

    /// Adds to the entries `out` of directory `p` (normalized) what's
    /// mounted right under it, in place of what has its name.
    fn add_mounts(&self, p: &[u8], out: &mut Vec<(Vec<u8>, &'static dyn FileSystem, usize)>) {
        for m in self.mounts.borrow().iter() {
            let at = m.at.as_bytes();
            if at.is_empty() || parent(at) != p {
                continue;
            }
            let name = name_of(at);
            let Ok(node) = m.fs.lookup(b"") else { continue };
            out.retain(|(n, ..)| n != name);
            out.push((name.to_vec(), m.fs, node));
        }
    }

    /// The run's output. What's written in place (`/dev`) isn't in it.
    pub fn output_tree(&self) -> Tree {
        self.view_tree(&|path, written| written && !under(&path[1..], b"tmp"))
    }

    /// Starts the run with what `from`'s wrote and deleted so far: a copy
    /// of its layer, files shared until written. For a clone of a stopped
    /// process that `from` served, going on in these files
    /// (`purebin_run`'s startups); its own mount points stay reachable.
    pub fn continue_writes(&self, from: &Files) {
        let layer = self.layer();
        layer.copy_from(from.layer());
        for m in self.mounts.borrow().iter().filter(|m| m.point_in_layer) {
            layer.mount_point(m.at.as_bytes());
        }
    }

    /// True if the run wrote anything, `/tmp` included.
    pub fn wrote_anything(&self) -> bool {
        self.view_tree(&|_, written| written).hash() != Tree::empty().hash()
    }

    /// What the run deleted of its inputs, as absolute paths, except
    /// under `/tmp`. A directory it made where it had deleted one is named
    /// too, since the output has only what's in the new one.
    pub fn deleted_inputs(&self) -> Vec<String> {
        self.layer()
            .deleted()
            .iter()
            .filter(|p| !under(p, b"tmp"))
            .map(|p| String::from_utf8_lossy(&[&b"/"[..], p].concat()).into_owned())
            .collect()
    }

    /// The program's view as a tree, of what's under the layer: what
    /// `keep` keeps of it, path by path.
    ///
    /// `keep` is told whether the run made or changed the path; for a
    /// directory, whether it made it or anything in it. A directory it
    /// doesn't keep goes with everything in it. Asked about a directory as
    /// if unwritten, its false means nothing unwritten in it is kept.
    ///
    /// A directory the run made is kept even if empty, any other only with
    /// something in it. A directory `keep` keeps that the run wrote nothing
    /// in is kept whole: the input's subtree, shared and not walked.
    pub(super) fn view_tree(&self, keep: &dyn Fn(&[u8], bool) -> bool) -> Tree {
        let mut b = TreeBuilder::new();
        self.collect(b"", keep, &mut b);
        b.finish()
    }

    /// Adds what `keep` keeps in directory `dir` (normalized) to `b`;
    /// true if anything. What's below the layer there is looked at only if
    /// `keep` keeps the directory as if the run hadn't written it.
    /// Otherwise nothing unwritten in it can be kept, and a snapshot below
    /// isn't listed for nothing.
    fn collect(&self, dir: &[u8], keep: &dyn Fn(&[u8], bool) -> bool, b: &mut TreeBuilder) -> bool {
        let layer = self.layer();
        let mut any = false;
        let below = keep(&[&b"/"[..], dir].concat(), false);
        // Once its program ended, so nothing waits.
        let entries = self.entries(dir, below).map_err(Stopped::unwaited);
        for (name, fs, node) in entries.unwrap_or_default() {
            let p = join(dir, &name);
            let Ok((_, _, mounted)) = self.mount_at(&p) else {
                continue;
            };
            if !mounted.overlaid {
                continue; // written in place
            }
            let abs = [&b"/"[..], &p].concat();
            let at = String::from_utf8_lossy(&abs);
            let layered = match layer.at(&p) {
                Layered::Entry(n) => Some(n),
                _ => None,
            };
            let st = fs.stat(node);
            if !keep(&abs, layered.is_some()) {
                continue;
            }
            if is_dir(&st) {
                if layered.is_none()
                    && !self
                        .mounts
                        .borrow()
                        .iter()
                        .any(|m| m.at.as_bytes() != p && under(m.at.as_bytes(), &p))
                {
                    // Nothing written in it: the input's, shared.
                    any |= self.input_entry(&p, &at, b);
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
                any = true;
            } else {
                if layered.is_none() {
                    // The input's file, shared. Its bytes needn't be here
                    // (a cache hit's are fetched when opened).
                    if self.input_entry(&p, &at, b) {
                        any = true;
                        continue;
                    }
                }
                // A file the run wrote: the layer has its bytes. (An
                // input's is its tree's entry, above.)
                let bytes = fs.contents(node).expect("a file the run wrote has its bytes");
                b.file_bytes(&at, bytes);
                any = true;
            }
        }
        any
    }

    /// The entries of directory `p` (normalized, under the layer) in the
    /// program's view: the layer's, and with `below` also those below that
    /// it doesn't cover and what's mounted right under `p`. Not a recorded
    /// read: the caller's walk recorded reaching `p`, and listing it below
    /// is recorded when it's opened.
    fn entries(
        &self,
        p: &[u8],
        below: bool,
    ) -> Result<Vec<(Vec<u8>, &'static dyn FileSystem, usize)>, Stopped> {
        let layer = self.layer();
        let mut out: Vec<(Vec<u8>, &'static dyn FileSystem, usize)> = Vec::new();
        let mut through = below;
        if let Layered::Entry(node) = layer.at(p) {
            out.extend(
                layer
                    .children(node)
                    .unwrap_or_default() // the layer's are always here
                    .into_iter()
                    .map(|(name, c)| (name, layer as &'static dyn FileSystem, c)),
            );
            through &= !layer.is_opaque(node);
        }
        if through
            && let Some((fs, node, _)) = self.below(p)?.filter(|(fs, n, _)| is_dir(&fs.stat(*n)))
        {
            let Some(children) = fs.children(node) else {
                let at = Path::parse(p)?;
                return Err(Stopped::Contents { fs, node, at });
            };
            for (name, c) in children {
                if matches!(layer.at(&join(p, &name)), Layered::Absent) {
                    out.push((name, fs, c));
                }
            }
        }
        if below {
            self.add_mounts(p, &mut out);
        }
        Ok(out)
    }

    /// Opens directory `node` at walked path `w` for listing, if it is a
    /// layer's directory: every listing of one is [`entries`](Self::entries)
    /// with what's below and the mounts right under it, so a directory
    /// that exists only above a mount (`/nix` for `/nix/store`) lists it.
    /// Reading the directory below, if one shows through, is recorded.
    /// `None` for another file system's directory, which lists itself.
    pub(super) fn open_dir(
        &self,
        w: &Walked,
        node: usize,
    ) -> Result<Option<Rc<dyn OpenFile>>, Stopped> {
        if !self.is_layer(w.fs) {
            return Ok(None);
        }
        let p = w.full.as_bytes();
        let entries = self.entries(p, true)?; // what's below is here then
        if !self.layer().is_opaque(node)
            && let Some((fs, under, rel)) = self.below(p)?
            && is_dir(&fs.stat(under))
            && let Some(reads) = self.reads(fs)
        {
            reads.opened(rel.as_bytes(), under, &fs.open(under, Access::READ)?);
        }
        let entries = entries
            .into_iter()
            .map(|(name, fs, c)| {
                let st = fs.stat(c);
                let dtype = if is_link(&st) {
                    super::DT_LNK
                } else if is_dir(&st) {
                    super::DT_DIR
                } else {
                    super::DT_REG
                };
                (st.ino, dtype, name)
            })
            .collect();
        let dotdot = match self.lookup_now(&[b"/", parent(p)].concat(), true) {
            Ok((fs, n, _)) => fs.stat(n).ino,
            Err(Stopped::Errno(_)) => 0,
            Err(stopped) => return Err(stopped),
        };
        Ok(Some(Rc::new(Listing {
            stat: w.fs.stat(node),
            dotdot,
            entries,
            path: p.to_vec(),
        })))
    }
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
        super::put_listing(out, pos, self.stat.ino, self.dotdot, |i| {
            self.entries
                .get(i)
                .map(|(ino, t, name)| (*ino, *t, &name[..]))
        })
    }

    fn path(&self) -> Option<Vec<u8>> {
        Some(self.path.clone())
    }
}
