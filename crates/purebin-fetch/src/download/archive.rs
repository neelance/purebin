//! An archive download: a `.tar.gz` (a [`Downloads::file`] pinned by its
//! SHA-256), unpacked by the kernel; programs get binaries from it, file
//! systems get its trees.
//!
//! ```ignore
//! let node = downloads.archive(NODE_URL, NODE_SHA256);
//! let p = k.program_later(&["node", ...]);
//! node.binary_for(p, "node-v26.13.1-linux-arm64/bin/node");
//! files.mount("/usr/lib/node_modules/npm", node.tree("node-v26.13.1-linux-arm64/lib/node_modules/npm"));
//! ```
//!
//! At boot the kernel looks in the cache for what this archive (by its
//! SHA-256) gave before, for these wanted paths (`downloads/<key>`, a
//! tree record): if it's there, the archive isn't needed. Else it asks
//! [`Downloads`] for the archive (from the cache's blobs, or fetched),
//! unpacks the wanted files and trees (gzip and tar, streamed: binaries go
//! straight into page-aligned memory, mapped in place by the ELF loader),
//! stores them in the cache, gives the programs their binaries and fills
//! the trees (empty until then). The key is the archive's hash and the
//! wanted paths, not the kernel's identity: rebuilding the kernel keeps
//! the hit.
//!
//! If the archive can't be had, that's logged and the programs that need
//! a binary from it don't start (the kernel reports them as waiting).
//!
//! Shortcuts: gzip only (no xz); the archive is held in RAM while it's
//! unpacked; tar's hard links and special files are skipped.

use alloc::format;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use super::{Downloads, Fetch, Hash, Later};
use purebin::{leak, leak_str};
use purebin::hash::sha256;
use purebin::kernel::{Program, StartSignal, Subsystem, Template};
use purebin_host::cache::hex;
use purebin_posix::fs::{FileSystem, Ram};
use purebin::syscall::Errno;

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    /// Look in the cache for what was unpacked before.
    Lookup,
    /// Wait for the archive.
    Fetch,
    Done,
    /// The archive couldn't be had.
    Failed,
}

/// A `.tar.gz` download (see the [module docs](self)).
pub struct Archive {
    downloads: &'static Downloads,
    url: &'static str,
    sha256: [u8; 32],
    fetch: RefCell<Option<Rc<Fetch>>>,
    binaries: RefCell<Vec<(&'static str, Target)>>,
    trees: RefCell<Vec<(&'static str, &'static Later)>>,
    phase: Cell<Phase>,
    /// Programs that start once it's unpacked ([`Program::start_after`]).
    waiting: RefCell<Vec<&'static Program>>,
}

/// Who gets a binary from the archive.
enum Target {
    Program(&'static Program),
    Template(&'static Template),
}

impl Archive {
    pub(super) fn new(downloads: &'static Downloads, url: &'static str, sha256: [u8; 32]) -> &'static Archive {
        let a: &'static Archive = alloc::boxed::Box::leak(alloc::boxed::Box::new(Archive {
            downloads,
            url,
            sha256,
            fetch: RefCell::new(None),
            binaries: RefCell::default(),
            trees: RefCell::default(),
            phase: Cell::new(Phase::Lookup),
            waiting: RefCell::default(),
        }));
        purebin::kernel::register_subsystem(a);
        a
    }

    /// `program` (from [`Kernel::program_later`](purebin::Kernel::program_later))
    /// gets the file at `path` in the archive as its binary.
    pub fn binary_for(&self, program: &'static Program, path: &'static str) -> &Self {
        self.binaries.borrow_mut().push((path, Target::Program(program)));
        self
    }

    /// `template` (from [`Kernel::template`](purebin::Kernel::template) or
    /// `sys::spawn`, made with an empty binary) gets the file at `path` as
    /// its binary: for programs started later (an `execve` into it).
    pub fn binary_for_template(&self, template: &'static Template, path: &'static str) -> &Self {
        self.binaries.borrow_mut().push((path, Target::Template(template)));
        self
    }

    /// The directory `prefix` in the archive as a read-only file system
    /// (empty until the archive is unpacked).
    pub fn tree(&self, prefix: &'static str) -> &'static dyn FileSystem {
        let later = Later::new();
        self.trees.borrow_mut().push((prefix, later));
        later
    }

    /// Paths of the archive this download keeps.
    fn wanted(&self, path: &[u8]) -> bool {
        self.binaries.borrow().iter().any(|(p, _)| p.as_bytes() == path)
            || self.trees.borrow().iter().any(|(p, _)| path == p.as_bytes() || path.strip_prefix(p.as_bytes()).is_some_and(|r| r.starts_with(b"/")))
    }

    /// The cache's record for this archive and these wanted paths
    /// (its name in `downloads`).
    fn key(&self) -> Vec<u8> {
        let mut spec = format!("download\0{}", hex(&self.sha256)).into_bytes();
        let mut wanted: Vec<&str> = self.binaries.borrow().iter().map(|(p, _)| *p).collect();
        wanted.extend(self.trees.borrow().iter().map(|(p, _)| *p));
        wanted.sort();
        for w in wanted {
            spec.push(0);
            spec.extend_from_slice(w.as_bytes());
        }
        hex(&sha256(&spec)).into_bytes()
    }

    /// What was unpacked before, from the cache (`None`: not there).
    fn from_cache(&self) -> Option<Vec<Entry>> {
        let cache = self.downloads.cache;
        let record = cache.client.borrow_mut().read_file(&[b"downloads/", &self.key()[..]].concat()).ok()?;
        let tree = record.strip_prefix(b"tree ")?.trim_ascii();
        let manifest = cache.get_blob(b"trees", tree)?;
        let binaries: Vec<&str> = self.binaries.borrow().iter().map(|(p, _)| *p).collect();
        let mut entries = Vec::new();
        for line in manifest.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            let f: Vec<&[u8]> = line.splitn(4, |&b| b == b'\t').collect();
            match f[..] {
                [b"d", path] => entries.push(Entry { path: path.to_vec(), kind: Kind::Dir }),
                [b"l", target, path] => entries.push(Entry { path: path.to_vec(), kind: Kind::Link(target.to_vec()) }),
                [b"f", mode, blob, path] => {
                    let data = cache.get_blob(b"blobs", blob)?;
                    let mode = u32::from_str_radix(core::str::from_utf8(mode).ok()?, 8).ok()?;
                    let data = if binaries.iter().any(|b| b.as_bytes() == path) { aligned_copy(&data) } else { leak(data) };
                    entries.push(Entry { path: path.to_vec(), kind: Kind::File(data, mode) });
                }
                _ => return None,
            }
        }
        Some(entries)
    }

    /// Stores what was unpacked: blobs, a manifest, the record.
    fn store(&self, entries: &[Entry]) -> Result<(), Errno> {
        let cache = self.downloads.cache;
        let mut lines: Vec<Vec<u8>> = Vec::new();
        for e in entries {
            lines.push(match &e.kind {
                Kind::Dir => [&b"d\t"[..], &e.path].concat(),
                Kind::Link(t) => [&b"l\t"[..], t, b"\t", &e.path].concat(),
                Kind::File(data, mode) => {
                    let blob = cache.put_blob(b"blobs", data)?;
                    [format!("f\t{mode:o}\t{}\t", hex(&blob)).as_bytes(), &e.path].concat()
                }
            });
        }
        lines.sort();
        let mut manifest = Vec::new();
        for l in lines {
            manifest.extend_from_slice(&l);
            manifest.push(b'\n');
        }
        let tree = cache.put_blob(b"trees", &manifest)?;
        cache.put(b"downloads", &self.key(), format!("tree {}\n", hex(&tree)).as_bytes())
    }

    /// Gives the programs their binaries and fills the trees.
    fn deliver(&self, entries: &[Entry]) {
        for (path, target) in self.binaries.borrow().iter() {
            match (entries.iter().find(|e| e.path == path.as_bytes()), target) {
                (Some(Entry { kind: Kind::File(data, _), .. }), Target::Program(p)) => p.set_binary(data),
                (Some(Entry { kind: Kind::File(data, _), .. }), Target::Template(t)) => t.set_binary(data),
                (_, Target::Program(p)) => purebin::klog!("download: {path} isn't a file in {}: [{}] doesn't start", self.url, p.name()),
                (_, Target::Template(t)) => purebin::klog!("download: {path} isn't a file in {}: {} has no binary", self.url, t.name()),
            }
        }
        for (prefix, later) in self.trees.borrow().iter() {
            let ram = Ram::new();
            for e in entries {
                let Some(rel) = e.path.strip_prefix(prefix.as_bytes()).and_then(|r| r.strip_prefix(b"/")) else { continue };
                if rel.is_empty() {
                    continue;
                }
                let at = leak_str(&[b"/", rel].concat());
                match &e.kind {
                    Kind::Dir => {
                        ram.dir(at);
                    }
                    Kind::Link(t) => {
                        ram.symlink(at, leak_str(t));
                    }
                    Kind::File(data, mode) if mode & 0o111 != 0 => {
                        ram.executable(at, data);
                    }
                    Kind::File(data, _) => {
                        ram.file(at, data);
                    }
                }
            }
            later.fill(ram);
        }
        let waiting: Vec<_> = self.waiting.borrow_mut().drain(..).collect();
        for p in waiting {
            p.start();
        }
    }
}

/// Programs that need its trees (a dynamic loader, libraries) start once
/// it's unpacked: `p.start_after(archive)`.
impl StartSignal for Archive {
    fn add_waiting(&self, program: &'static Program) {
        if self.phase.get() == Phase::Done {
            program.start();
        } else {
            self.waiting.borrow_mut().push(program);
        }
    }

    fn ready(&self) -> bool {
        self.phase.get() == Phase::Done
    }
}

impl Subsystem for Archive {
    fn idle(&self) -> bool {
        match self.phase.get() {
            Phase::Lookup => {
                if let Some(entries) = self.from_cache() {
                    purebin::klog!("download: {} from the cache", self.url);
                    self.phase.set(Phase::Done); // before the waiting programs start
                    self.deliver(&entries);
                } else {
                    *self.fetch.borrow_mut() = Some(self.downloads.file(self.url, Hash::Sha256(self.sha256)));
                    self.phase.set(Phase::Fetch);
                }
                true
            }
            Phase::Fetch => {
                let fetch = self.fetch.borrow_mut().take().expect("download: no fetch");
                if !fetch.done() {
                    *self.fetch.borrow_mut() = Some(fetch);
                    return false;
                }
                let Some(archive) = fetch.take() else {
                    purebin::klog!("download: {} couldn't be had: what needs it doesn't start", self.url);
                    self.phase.set(Phase::Failed);
                    return true;
                };
                self.phase.set(Phase::Done); // before the waiting programs start
                purebin::klog!("download: unpacking {} ({} MB)", self.url, archive.len() >> 20);
                let entries = untar(&gunzip_stream(&archive), self);
                drop(archive); // its memory goes back
                if let Err(e) = self.store(&entries) {
                    purebin::klog!("download: storing in the cache failed: errno {}", e.0); // only costs time next boot
                }
                self.deliver(&entries);
                true
            }
            Phase::Done | Phase::Failed => false,
        }
    }
}

/// An unpacked entry, path relative to the archive's top.
struct Entry {
    path: Vec<u8>,
    kind: Kind,
}

enum Kind {
    Dir,
    Link(Vec<u8>),
    /// Contents (page-aligned for binaries) and permission bits.
    File(&'static [u8], u32),
}

/// A copy of `data` in page-aligned memory that stays (a binary: the ELF
/// loader maps its pages in place).
fn aligned_copy(data: &[u8]) -> &'static [u8] {
    let out = aligned(data.len());
    out.copy_from_slice(data);
    out
}

fn aligned(len: usize) -> &'static mut [u8] {
    let addr = purebin::mmu::alloc_contiguous(len.max(1)).expect("download: out of memory for a binary");
    unsafe { core::slice::from_raw_parts_mut(addr as *mut u8, len) }
}

/// gzip's deflate stream, decompressed in pieces handed to `sink`.
struct Gunzip<'a> {
    data: &'a [u8],
}

fn gunzip_stream(data: &[u8]) -> Gunzip<'_> {
    Gunzip { data }
}

impl Gunzip<'_> {
    /// Calls `f` with every piece of the decompressed data. Several gzip
    /// members one after another (an Alpine package: signature, control
    /// and data, one tar stream) decompress as one.
    fn for_each(&self, mut f: impl FnMut(&[u8])) {
        use miniz_oxide::inflate::stream::{InflateState, inflate};
        use miniz_oxide::{DataFormat, MZFlush, MZStatus};
        let d = self.data;
        let mut at = 0;
        let mut out = alloc::vec![0u8; 256 << 10];
        loop {
            assert!(d.len() > at + 18 && d[at] == 0x1f && d[at + 1] == 0x8b && d[at + 2] == 8, "download: not a gzip file");
            let flags = d[at + 3];
            at += 10;
            if flags & 4 != 0 {
                at += 2 + u16::from_le_bytes([d[at], d[at + 1]]) as usize; // FEXTRA
            }
            for bit in [8, 16] {
                if flags & bit != 0 {
                    at += d[at..].iter().position(|&b| b == 0).unwrap_or(0) + 1; // FNAME, FCOMMENT
                }
            }
            if flags & 2 != 0 {
                at += 2; // FHCRC
            }
            let mut state = InflateState::new_boxed(DataFormat::Raw);
            loop {
                let r = inflate(&mut state, &d[at..], &mut out, MZFlush::None);
                at += r.bytes_consumed;
                f(&out[..r.bytes_written]);
                match r.status {
                    Ok(MZStatus::StreamEnd) => break,
                    Ok(_) if r.bytes_consumed == 0 && r.bytes_written == 0 => panic!("download: the gzip data ends early"),
                    Ok(_) => {}
                    Err(e) => panic!("download: bad gzip data ({e:?})"),
                }
            }
            at += 8; // CRC-32 and size
            if d.get(at..at + 2) != Some(&[0x1f, 0x8b]) {
                return;
            }
        }
    }
}

/// Where the data of the tar entry being read goes.
enum Sink {
    Skip,
    Collect(Vec<u8>),
    Aligned(&'static mut [u8], usize),
}

/// Unpacks the wanted entries of the tar stream in `gz`.
fn untar(gz: &Gunzip, dl: &Archive) -> Vec<Entry> {
    let binaries: Vec<&'static str> = dl.binaries.borrow().iter().map(|(p, _)| *p).collect();
    let mut entries = Vec::new();
    let mut header = [0u8; 512];
    let (mut hlen, mut remaining, mut pad) = (0usize, 0usize, 0usize);
    let mut sink = Sink::Skip;
    // The entry being read: its path, type, mode; names from GNU/pax headers.
    let (mut cur_path, mut cur_type, mut cur_mode): (Vec<u8>, u8, u32) = (Vec::new(), 0, 0);
    let (mut long_name, mut long_link): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
    let mut done = false;
    let mut files = 0;
    gz.for_each(|mut data| {
        while !data.is_empty() && !done {
            if remaining > 0 {
                let n = remaining.min(data.len());
                match &mut sink {
                    Sink::Skip => {}
                    Sink::Collect(v) => v.extend_from_slice(&data[..n]),
                    Sink::Aligned(buf, at) => {
                        buf[*at..*at + n].copy_from_slice(&data[..n]);
                        *at += n;
                    }
                }
                data = &data[n..];
                remaining -= n;
                if remaining == 0 {
                    finish(&mut sink, &mut entries, &mut cur_path, cur_type, cur_mode, &mut long_name, &mut long_link, &mut files);
                }
            } else if pad > 0 {
                let n = pad.min(data.len());
                data = &data[n..];
                pad -= n;
            } else {
                let n = (512 - hlen).min(data.len());
                header[hlen..hlen + n].copy_from_slice(&data[..n]);
                hlen += n;
                data = &data[n..];
                if hlen < 512 {
                    continue;
                }
                hlen = 0;
                if header.iter().all(|&b| b == 0) {
                    done = true; // end of archive
                    break;
                }
                let size = tar_number(&header[124..136]);
                cur_type = header[156];
                cur_mode = tar_number(&header[100..108]) as u32 & 0o7777;
                let field = |from: usize, len: usize| {
                    let f = &header[from..from + len];
                    f[..f.iter().position(|&b| b == 0).unwrap_or(len)].to_vec()
                };
                cur_path = match long_name.take() {
                    Some(p) => p,
                    None if &header[257..263] == b"ustar\0" && header[345] != 0 => [field(345, 155), b"/".to_vec(), field(0, 100)].concat(),
                    None => field(0, 100),
                };
                if long_link.is_none() {
                    long_link = Some(field(157, 100));
                }
                let mut p = &cur_path[..];
                while let Some(rest) = p.strip_prefix(b"./") {
                    p = rest;
                }
                cur_path = p.strip_suffix(b"/").unwrap_or(p).to_vec();
                let is_meta = matches!(cur_type, b'L' | b'K' | b'x' | b'g');
                sink = if is_meta {
                    Sink::Collect(Vec::new())
                } else if matches!(cur_type, b'0' | 0 | b'7') && dl.wanted(&cur_path) {
                    if binaries.iter().any(|b| b.as_bytes() == cur_path) { Sink::Aligned(aligned(size), 0) } else { Sink::Collect(Vec::with_capacity(size)) }
                } else {
                    Sink::Skip
                };
                remaining = size;
                pad = (512 - size % 512) % 512;
                if size == 0 {
                    finish(&mut sink, &mut entries, &mut cur_path, cur_type, cur_mode, &mut long_name, &mut long_link, &mut files);
                }
            }
        }
    });
    let _ = files;
    // Directories and links (no data) were recorded as they came; files too.
    entries.retain(|e: &Entry| dl.wanted(&e.path));
    purebin::klog!("download: unpacked {} entries", entries.len());
    entries
}

/// The current tar entry is complete: record it (or the name a GNU/pax
/// header gave for the next one).
#[allow(clippy::too_many_arguments)]
fn finish(sink: &mut Sink, entries: &mut Vec<Entry>, path: &mut Vec<u8>, typ: u8, mode: u32, long_name: &mut Option<Vec<u8>>, long_link: &mut Option<Vec<u8>>, files: &mut usize) {
    let data = core::mem::replace(sink, Sink::Skip);
    let link = long_link.take().unwrap_or_default();
    match typ {
        b'L' | b'K' => {
            if let Sink::Collect(v) = data {
                let name = v[..v.iter().position(|&b| b == 0).unwrap_or(v.len())].to_vec();
                if typ == b'L' { *long_name = Some(name) } else { *long_link = Some(name) }
            }
        }
        b'x' => {
            if let Sink::Collect(v) = data {
                for (k, val) in pax_records(&v) {
                    match k {
                        b"path" => *long_name = Some(val.to_vec()),
                        b"linkpath" => *long_link = Some(val.to_vec()),
                        _ => {}
                    }
                }
            }
        }
        b'5' => entries.push(Entry { path: core::mem::take(path), kind: Kind::Dir }),
        b'2' => entries.push(Entry { path: core::mem::take(path), kind: Kind::Link(link) }),
        b'0' | 0 | b'7' => match data {
            Sink::Collect(v) => {
                *files += 1;
                entries.push(Entry { path: core::mem::take(path), kind: Kind::File(leak(v), mode) });
            }
            Sink::Aligned(buf, _) => {
                *files += 1;
                entries.push(Entry { path: core::mem::take(path), kind: Kind::File(buf, mode) });
            }
            Sink::Skip => {}
        },
        _ => {} // hard links, devices, global pax headers: skipped
    }
}

use purebin_posix::fs::read_only::{pax_records, tar_number};
