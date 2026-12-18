//! How the action cache (`purebin_cache`) stores a tree as blobs and reads
//! it back: blob references ([`Ref`]), a manifest's lines ([`Line`]),
//! which small files share a pack ([`tree_lines`]), where a large
//! manifest is cut into chunks ([`store_lines`]), and a part of a stored
//! tree as its manifest's lines ([`cut`]). Functions only: the cache
//! stores and reads the blobs they name, and gives the hash (SHA-256,
//! the CPU's in the kernel). Tested on the host.
//!
//! A manifest has one line per path, in path order, its fields separated
//! by tabs and the path last (it may hold tabs itself):
//!
//! - `d <path>`: a directory;
//! - `l <target>\0<path>`: a symbolic link, its target ended by a NUL
//!   (which no name holds), since both may hold tabs;
//! - `f <blob> <path>`: a file larger than [`PACKED`], its own blob;
//! - `p <file> <pack> <offset> <path>`: a smaller file, its own reference
//!   and where it is in its pack (`<pack>` and `<offset>` separated by a
//!   space);
//! - `c <chunk> <first path>`: in a manifest cut into chunks, a chunk and
//!   its first line's path.
//!
//! A reference is `<sha256 hex> <size>`. Every blob is named by its hash,
//! so the same file, pack or chunk in two trees is one blob: packs and
//! chunks end where their contents say, not at a count, so an edit moves
//! only the one around it.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;
use core::task::Poll;
use core::{mem, str};

/// Files of up to this many bytes go into packs ([`tree_lines`]).
pub const PACKED: usize = 64 << 10;
/// A pack's most bytes.
pub const PACK_MAX: usize = 4 << 20;
/// A manifest's chunks' expected size ([`store_lines`]). A manifest of up
/// to this many bytes is one blob.
pub const CHUNK: usize = 64 << 10;
/// A chunk's most bytes.
pub const CHUNK_MAX: usize = 1 << 20;

/// The hash that names blobs, SHA-256: the caller's.
pub type Hash<'a> = &'a dyn Fn(&[u8]) -> [u8; 32];

/// A blob's reference: its SHA-256 (hex) and size, `<hash> <size>` in
/// records and manifests. A remote cache reads a blob by both.
#[derive(Clone, Debug, PartialEq)]
pub struct Ref {
    pub hash: Vec<u8>,
    pub size: u64,
}

impl Ref {
    /// The reference of blob `data`.
    pub fn of(data: &[u8], sha: Hash<'_>) -> Ref {
        Ref::with(&sha(data), data.len())
    }

    /// The blob of `size` bytes whose SHA-256 is `sha`.
    pub fn with(sha: &[u8; 32], size: usize) -> Ref {
        Ref {
            hash: hex(sha).into_bytes(),
            size: size as u64,
        }
    }

    /// `<hash> <size>`, the hash 64 lowercase hex digits.
    pub fn parse(text: &[u8]) -> Option<Ref> {
        let at = text.iter().position(|&b| b == b' ')?;
        let (hash, size) = (&text[..at], &text[at + 1..]);
        if hash.len() != 64 || !hash.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        Some(Ref {
            hash: hash.to_vec(),
            size: str::from_utf8(size).ok()?.parse().ok()?,
        })
    }

    /// `<hash> <size>`.
    pub fn text(&self) -> Vec<u8> {
        [&self.hash[..], format!(" {}", self.size).as_bytes()].concat()
    }

    /// Its entry: `cas/<hash>`.
    pub fn path(&self) -> Vec<u8> {
        [&b"cas/"[..], &self.hash].concat()
    }
}

/// `h` as lowercase hex digits.
pub fn hex(h: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    h.iter()
        .flat_map(|b| {
            [
                DIGITS[(b >> 4) as usize] as char,
                DIGITS[(b & 15) as usize] as char,
            ]
        })
        .collect()
}

/// 64 hex digits as 32 bytes.
pub fn unhex(hex: &[u8]) -> Option<[u8; 32]> {
    let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = [0; 32];
    if hex.len() != 64 {
        return None;
    }
    for (i, pair) in hex.chunks(2).enumerate() {
        out[i] = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(out)
}

/// A manifest's line, parsed (the crate docs: the format).
#[derive(Clone, Debug, PartialEq)]
pub enum Line<'a> {
    Dir {
        path: &'a [u8],
    },
    Link {
        target: &'a [u8],
        path: &'a [u8],
    },
    File {
        blob: Ref,
        path: &'a [u8],
    },
    Packed {
        file: Ref,
        pack: Ref,
        offset: usize,
        path: &'a [u8],
    },
    Chunk {
        chunk: Ref,
        first: &'a [u8],
    },
}

impl<'a> Line<'a> {
    /// `line`, or `None` if it's damaged.
    pub fn parse(line: &'a [u8]) -> Option<Line<'a>> {
        let f: Vec<&[u8]> = line.splitn(fields(line), |&b| b == b'\t').collect();
        Some(match f[..] {
            [b"d", path] => Line::Dir { path },
            [b"l", link] => {
                let at = link.iter().position(|&b| b == 0)?;
                Line::Link {
                    target: &link[..at],
                    path: &link[at + 1..],
                }
            }
            [b"f", blob, path] => Line::File {
                blob: Ref::parse(blob)?,
                path,
            },
            [b"p", file, pack, path] => {
                let split = pack.iter().rposition(|&b| b == b' ')?;
                Line::Packed {
                    file: Ref::parse(file)?,
                    pack: Ref::parse(&pack[..split])?,
                    offset: str::from_utf8(&pack[split + 1..]).ok()?.parse().ok()?,
                    path,
                }
            }
            [b"c", chunk, first] => Line::Chunk {
                chunk: Ref::parse(chunk)?,
                first,
            },
            _ => return None,
        })
    }

    /// The line's text, without its newline.
    pub fn text(&self) -> Vec<u8> {
        match self {
            Line::Dir { path } => [&b"d\t"[..], path].concat(),
            Line::Link { target, path } => [&b"l\t"[..], target, b"\0", path].concat(),
            Line::File { blob, path } => [&b"f\t"[..], &blob.text(), b"\t", path].concat(),
            Line::Packed {
                file,
                pack,
                offset,
                path,
            } => [
                &b"p\t"[..],
                &file.text(),
                b"\t",
                &pack.text(),
                format!(" {offset}\t").as_bytes(),
                path,
            ]
            .concat(),
            Line::Chunk { chunk, first } => [&b"c\t"[..], &chunk.text(), b"\t", first].concat(),
        }
    }

    /// The blob its file is in: a file's own, or its pack.
    pub fn blob(&self) -> Option<&Ref> {
        match self {
            Line::File { blob, .. } => Some(blob),
            Line::Packed { pack, .. } => Some(pack),
            _ => None,
        }
    }
}

/// How many tab-separated fields a manifest line of its kind has: `d`
/// and its path; `l`, its target and path, ended by a NUL; `f` or `c`, one
/// reference, and the path; `p`, the file's reference, its pack's and the
/// offset, and the path. The path is the last, and may hold tabs.
fn fields(line: &[u8]) -> usize {
    match line.first() {
        Some(b'd' | b'l') => 2,
        Some(b'p') => 4,
        _ => 3,
    }
}

/// A manifest line's path: its last field (of a link's, after the NUL),
/// also of a damaged line.
pub fn line_path(line: &[u8]) -> &[u8] {
    let last = line
        .splitn(fields(line), |&b| b == b'\t')
        .last()
        .unwrap_or(&[]);
    match line.first() {
        Some(b'l') => last.splitn(2, |&b| b == 0).last().unwrap_or(&[]),
        _ => last,
    }
}

/// A tree's entry, for [`tree_lines`].
#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    Dir,
    Link(Vec<u8>),
    /// A file: its bytes' SHA-256 and size.
    File {
        sha: [u8; 32],
        size: usize,
    },
}

/// The manifest lines of the tree of `entries` (path, entry; any order),
/// sorted by path. A file of more than [`PACKED`] bytes is its own blob,
/// which the caller stores. The smaller ones go into packs, in path order:
/// a pack ends after a file whose hash begins with a zero byte (one in
/// 256), or at [`PACK_MAX`] bytes, so a changed file changes its own pack
/// and the rest are the same blobs again. `pack` stores each pack, the
/// files at those indices of `entries` one after another, and returns its
/// reference.
pub fn tree_lines(
    entries: &[(Vec<u8>, Entry)],
    pack: &mut dyn FnMut(&[usize]) -> Ref,
) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    let mut small = Vec::new();
    for (i, (path, entry)) in entries.iter().enumerate() {
        match entry {
            Entry::Dir => lines.push(Line::Dir { path }.text()),
            Entry::Link(target) => lines.push(Line::Link { target, path }.text()),
            Entry::File { size, .. } if *size <= PACKED => small.push(i),
            Entry::File { sha, size } => lines.push(
                Line::File {
                    blob: Ref::with(sha, *size),
                    path,
                }
                .text(),
            ),
        }
    }
    small.sort_by(|&a, &b| entries[a].0.cmp(&entries[b].0));
    let file = |i: usize| match &entries[i].1 {
        Entry::File { sha, size } => (sha, *size),
        _ => unreachable!("only files are packed"),
    };
    let (mut members, mut bytes) = (Vec::new(), 0);
    for (n, &i) in small.iter().enumerate() {
        let (sha, size) = file(i);
        members.push((i, bytes));
        bytes += size;
        if sha[0] == 0 || bytes >= PACK_MAX || n + 1 == small.len() {
            let indices: Vec<usize> = members.iter().map(|&(i, _)| i).collect();
            let p = pack(&indices);
            for (i, offset) in members.drain(..) {
                let (sha, size) = file(i);
                let path = &entries[i].0;
                let line = Line::Packed {
                    file: Ref::with(sha, size),
                    pack: p.clone(),
                    offset,
                    path,
                };
                lines.push(line.text());
            }
            bytes = 0;
        }
    }
    lines.sort_by(|a, b| line_path(a).cmp(line_path(b)));
    lines
}

/// Stores a manifest's lines, sorted by path, and returns the reference of
/// its root. `put` stores a blob and returns its reference. A manifest of
/// up to [`CHUNK`] bytes is one blob.
///
/// A larger one is cut into chunks, after a line whose path's hash is
/// below its share, or at [`CHUNK_MAX`] bytes. A line's share is its
/// length over `CHUNK`, which makes chunks of about `CHUNK` bytes whatever
/// the lines. A cut depends on its line alone, so removing a directory's
/// lines (a package) changes the chunk around them, and the others are the
/// same blobs again. The chunks are listed in `c` lines, and the list is
/// stored the same way, its level salting its cuts.
pub fn store_lines(lines: Vec<Vec<u8>>, sha: Hash<'_>, put: &mut dyn FnMut(Vec<u8>) -> Ref) -> Ref {
    store_level(lines, 0, sha, put)
}

fn store_level(
    lines: Vec<Vec<u8>>,
    level: u8,
    sha: Hash<'_>,
    put: &mut dyn FnMut(Vec<u8>) -> Ref,
) -> Ref {
    let joined = |lines: &[Vec<u8>]| -> Vec<u8> {
        let mut r = Vec::new();
        for l in lines {
            r.extend_from_slice(l);
            r.push(b'\n');
        }
        r
    };
    if lines.iter().map(|l| l.len() + 1).sum::<usize>() <= CHUNK {
        return put(joined(&lines));
    }
    let mut list = Vec::new();
    let (mut chunk, mut first) = (Vec::new(), 0);
    for (i, line) in lines.iter().enumerate() {
        chunk.extend_from_slice(line);
        chunk.push(b'\n');
        let h = sha(&[&[level][..], line_path(line)].concat());
        let x = u64::from_be_bytes(h[..8].try_into().unwrap_or_default()) as u128;
        let cut = x < ((line.len() + 1) as u128) * (1u128 << 64) / CHUNK as u128;
        if cut || chunk.len() >= CHUNK_MAX || i + 1 == lines.len() {
            let chunk = put(mem::take(&mut chunk));
            list.push(
                Line::Chunk {
                    chunk,
                    first: line_path(&lines[first]),
                }
                .text(),
            );
            first = i + 1;
        }
    }
    // A list no shorter than half its lines would not end, so it's one
    // blob instead. That takes cuts after most lines, which these sizes
    // never make.
    if list.len() * 2 > lines.len() {
        return put(joined(&lines));
    }
    store_level(list, level + 1, sha, put)
}

/// A manifest's line: the blob it is in, and where.
pub type At = (Rc<Vec<u8>>, Range<usize>);

/// The lines of manifest blob `data` into `out`, with its chunks' lines in
/// place of their `c` lines ([`store_lines`]) as far as `get` has them
/// (`Pending` while one is asked for). `None` if one is missing or a line
/// damaged.
pub fn manifest_lines(
    get: &dyn Fn(&Ref) -> Poll<Option<Rc<Vec<u8>>>>,
    data: Rc<Vec<u8>>,
    out: &mut Vec<At>,
) -> Poll<Option<()>> {
    let mut pending = false;
    let mut at = 0;
    for line in data.split(|&b| b == b'\n') {
        let range = at..at + line.len();
        at += line.len() + 1;
        if line.is_empty() {
            continue;
        }
        if !line.starts_with(b"c\t") {
            out.push((data.clone(), range));
            continue;
        }
        let Some(Line::Chunk { chunk, .. }) = Line::parse(line) else {
            return Poll::Ready(None);
        };
        match get(&chunk) {
            Poll::Pending => pending = true,
            Poll::Ready(None) => return Poll::Ready(None),
            Poll::Ready(Some(chunk)) => match manifest_lines(get, chunk, out) {
                Poll::Pending => pending = true,
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Ready(Some(())) => {}
            },
        }
    }
    if pending {
        Poll::Pending
    } else {
        Poll::Ready(Some(()))
    }
}

/// The lines of the tree at `path` (normalized, `""` for all of it) of a
/// tree whose manifest's lines are `lines`, their paths relative to
/// `path`, in path order, and the hashes of the blobs its files are in.
/// `None` if `path` isn't a directory there, or a line under it is
/// damaged. A tree's part is what's at that path, links not followed.
pub fn cut(lines: &[At], path: &[u8]) -> Option<(Vec<Vec<u8>>, Vec<Vec<u8>>)> {
    let (mut cut, mut blobs) = (Vec::new(), BTreeSet::new());
    let mut dir = path.is_empty();
    for (chunk, range) in lines {
        let line = &chunk[range.clone()];
        let p = line_path(line);
        let rest = match p.strip_prefix(path) {
            _ if path.is_empty() => p,
            Some([]) => {
                dir = line.starts_with(b"d\t");
                continue;
            }
            Some([b'/', rest @ ..]) => rest,
            _ => continue,
        };
        if let Some(blob) = Line::parse(line)?.blob() {
            blobs.insert(blob.hash.clone());
        }
        cut.push([&line[..line.len() - p.len()], rest].concat());
    }
    // In path order, as stored (a manifest stored before that order was
    // right has file lines first).
    cut.sort_by(|a, b| line_path(a).cmp(line_path(b)));
    dir.then(|| (cut, blobs.into_iter().collect()))
}

#[cfg(test)]
mod tests;
