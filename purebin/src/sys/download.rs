//! Downloads: a file from the internet, pinned by its SHA-256, fetched by a
//! restricted program, verified and unpacked by the kernel, cached.
//!
//! ```ignore
//! let dl = sys::download::archive(cache, NODE_URL, NODE_SHA256);       // a .tar.gz
//! // The fetcher: a program the harness defines, with the permissions it
//! // gets (its syscall table), its files `dl.root()`, its network `net`.
//! let fetcher = k.program(purebin::include_aligned!(".../curl"), &["curl", "--fail", "--location", "--config", "/in/list"]);
//! fetcher_sockets.allow_outbound(purebin::outbound!("nodejs.org", 443));
//! dl.fetch_with(fetcher, net);
//! // What the kernel takes from the archive:
//! let npm = k.program_later(&["node", ...]);
//! dl.binary_for(npm, "node-v26.13.1-linux-arm64/bin/node");
//! files.mount("/usr/lib/node_modules/npm", dl.tree("node-v26.13.1-linux-arm64/lib/node_modules/npm"));
//! ```
//!
//! At boot the kernel looks in the cache ([`sys::cache`](crate::sys::cache))
//! for what this archive (by its SHA-256) gave before (`downloads/<key>`):
//! if it's there, nothing is downloaded or unpacked. Else for the archive
//! itself (a blob named by its SHA-256): it's unpacked again, e.g. when
//! other paths are wanted from it. Otherwise: once the kernel has resolved the fetcher's allowed hosts, it writes
//! `/in/list`, a curl config with their addresses and the URL (see
//! `Fetcher`), and starts it; the fetcher writes the archive to
//! `/out/archive`. The kernel checks the archive's SHA-256
//! (a mismatch stops the kernel), unpacks the wanted files and trees
//! (gzip and tar, streamed: binaries go straight into page-aligned memory,
//! mapped in place by the ELF loader), stores them in the cache, gives the
//! programs their binaries and fills the trees (empty until then). The
//! archive is stored too.
//!
//! The fetcher is untrusted: what it writes is used only if it hashes to
//! the pinned SHA-256. The cache key is the archive's hash and the wanted
//! paths, not the kernel's identity: rebuilding the kernel keeps the hit.
//!
//! Shortcuts: gzip only (no xz); the archive is held in RAM while it's
//! unpacked; tar's hard links and special files are skipped.

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};

use crate::hash::sha256;
use crate::kernel::{Program, StartSignal, Subsystem};
use crate::sys::cache::{Cache, hex};
use crate::sys::fd::{OpenFile, Stat};
use crate::sys::fs::{Access, FileSystem, Ram};
use crate::sys::net::Net;
use crate::syscall::{Ctx, Errno};

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    /// Look in the cache.
    Lookup,
    /// Run the fetcher.
    Fetch,
    Done,
}

/// A restricted program that downloads for the kernel ([`Download`],
/// [`sys::npm`](crate::sys::npm)), and its run: it starts once the kernel
/// has resolved the names of its allowed hosts. Its files: `/in/list`, a
/// curl config naming what to download (`url = "..."`, `output =
/// "/out/..."`) and where its hosts are (`resolve = "host:port:ip"`: the
/// kernel's answers, so curl needs no DNS), `/out` for what it writes,
/// `/etc/hosts` with the same addresses for other fetchers. Run curl with
/// `--config /in/list`.
pub(crate) struct Fetcher {
    pub(crate) root: &'static Ram,
    run: OnceCell<(&'static Program, &'static Net)>,
    /// What the next run downloads: (URL, output path).
    jobs: RefCell<Vec<(String, String)>>,
    started: Cell<bool>,
}

/// Holds a fetcher until [`Fetcher::poll`] starts it.
struct Held;

impl StartSignal for Held {
    fn add_waiting(&self, _program: &'static Program) {}
}

/// How a [`Fetcher`]'s run goes.
pub(crate) enum FetchState {
    /// Waiting for names or for the fetcher: nothing happened.
    Waiting,
    /// The fetcher was just started.
    Started,
    /// The fetcher exited with 0.
    Finished,
}

impl Fetcher {
    pub(crate) fn new() -> Fetcher {
        let root = Ram::new();
        root.dir("/out").dir("/etc").dir("/in");
        Fetcher { root, run: OnceCell::new(), jobs: RefCell::default(), started: Cell::new(false) }
    }

    /// The next run downloads `url` to `out` (in `/out`).
    pub(crate) fn want(&self, url: &str, out: String) {
        self.jobs.borrow_mut().push((url.into(), out));
    }

    /// `/in/list`: where the hosts are, then what to download.
    fn write_list(&self, net: &Net) {
        let jobs = self.jobs.borrow();
        let mut hosts: Vec<(&str, u16)> = jobs.iter().filter_map(|(url, _)| host_port(url)).collect();
        hosts.sort();
        hosts.dedup();
        let mut list = String::new();
        for (host, port) in hosts {
            let ips: Vec<String> = net.ips_of(host).iter().map(|ip| format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])).collect();
            if !ips.is_empty() {
                list += &format!("resolve = \"{host}:{port}:{}\"\n", ips.join(","));
            }
        }
        for (url, out) in jobs.iter() {
            list += &format!("url = {}\noutput = {}\n", quote(url), quote(out));
        }
        self.root.file("/in/list", leak(list.into_bytes()));
    }

    /// `fetcher` runs on `net` (its outbound hosts); it waits until
    /// [`poll`](Self::poll) starts it.
    pub(crate) fn set(&self, fetcher: &'static Program, net: &'static Net) {
        assert!(self.run.set((fetcher, net)).is_ok(), "download: one fetcher");
        fetcher.start_after(&Held);
    }

    pub(crate) fn is_set(&self) -> bool {
        self.run.get().is_some()
    }

    /// True while it waits for its hosts' names (from the network: DNS).
    pub(crate) fn waits_for_net(&self) -> bool {
        !self.started.get()
    }

    /// Starts the fetcher once its hosts' names are known (with them in its
    /// `/etc/hosts`), then watches it; panics if it fails (`what`: for the
    /// message).
    pub(crate) fn poll(&self, what: &str) -> FetchState {
        let (fetcher, net) = *self.run.get().expect("download: no fetcher");
        if !self.started.get() {
            if !net.outbound_resolved() {
                return FetchState::Waiting;
            }
            self.root.file("/etc/hosts", leak(net.hosts_file()));
            self.write_list(net);
            self.started.set(true);
            if fetcher.is_waiting() { fetcher.start() } else { fetcher.restart() }
            return FetchState::Started;
        }
        match fetcher.exit_status() {
            None => FetchState::Waiting,
            Some(0) => {
                self.started.set(false); // ready for another run
                self.jobs.borrow_mut().clear();
                FetchState::Finished
            }
            Some(code) => panic!("download: the fetcher failed (exit {code}) for {what}"),
        }
    }
}

/// `https://host[:port]/...` → (host, port).
fn host_port(url: &str) -> Option<(&str, u16)> {
    let rest = url.strip_prefix("https://")?;
    let authority = &rest[..rest.find('/').unwrap_or(rest.len())];
    match authority.rsplit_once(':') {
        Some((h, p)) => Some((h, p.parse().ok()?)),
        None => Some((authority, 443)),
    }
}

/// A string in curl's config format.
fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// A pinned download (see the [module docs](self)).
pub struct Download {
    cache: &'static Cache,
    url: &'static str,
    sha256: [u8; 32],
    fetcher: Fetcher,
    binaries: RefCell<Vec<(&'static str, &'static Program)>>,
    trees: RefCell<Vec<(&'static str, &'static Later)>>,
    phase: Cell<Phase>,
}

/// A `.tar.gz` at `url` whose SHA-256 is `sha256` (hex). Lives for the
/// rest of the run.
pub fn archive(cache: &'static Cache, url: &'static str, sha256: &'static str) -> &'static Download {
    let mut hash = [0u8; 32];
    assert!(sha256.len() == 64, "download: the SHA-256 must be 64 hex digits");
    for (i, b) in hash.iter_mut().enumerate() {
        *b = u8::from_str_radix(&sha256[2 * i..2 * i + 2], 16).expect("download: the SHA-256 must be hex");
    }
    let dl: &'static Download = Box::leak(Box::new(Download {
        cache,
        url,
        sha256: hash,
        fetcher: Fetcher::new(),
        binaries: RefCell::default(),
        trees: RefCell::default(),
        phase: Cell::new(Phase::Lookup),
    }));
    crate::kernel::register_subsystem(dl);
    dl
}

impl Download {
    /// The fetcher's file system: mount it as its root.
    pub fn root(&self) -> &'static dyn FileSystem {
        self.fetcher.root
    }

    /// `fetcher` downloads the archive (if the cache doesn't have it): it
    /// waits until the kernel has resolved the outbound hosts of `net`
    /// (the fetcher's network, see `Sockets::allow_outbound`), then
    /// starts with them in its `/etc/hosts`; it must write the archive to
    /// `/out/archive` and exit with 0.
    pub fn fetch_with(&'static self, fetcher: &'static Program, net: &'static Net) -> &'static Download {
        self.fetcher.set(fetcher, net);
        self
    }

    /// `program` (from [`Kernel::program_later`](crate::Kernel::program_later))
    /// gets the file at `path` in the archive as its binary.
    pub fn binary_for(&self, program: &'static Program, path: &'static str) -> &Self {
        self.binaries.borrow_mut().push((path, program));
        self
    }

    /// The directory `prefix` in the archive as a read-only file system
    /// (empty until the download is unpacked).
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
        let record = self.cache.client.borrow_mut().read_file(&[b"downloads/", &self.key()[..]].concat()).ok()?;
        let tree = record.strip_prefix(b"tree ")?.trim_ascii();
        let manifest = self.cache.get_blob(b"trees", tree)?;
        let binaries: Vec<&str> = self.binaries.borrow().iter().map(|(p, _)| *p).collect();
        let mut entries = Vec::new();
        for line in manifest.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            let f: Vec<&[u8]> = line.splitn(4, |&b| b == b'\t').collect();
            match f[..] {
                [b"d", path] => entries.push(Entry { path: path.to_vec(), kind: Kind::Dir }),
                [b"l", target, path] => entries.push(Entry { path: path.to_vec(), kind: Kind::Link(target.to_vec()) }),
                [b"f", mode, blob, path] => {
                    let data = self.cache.get_blob(b"blobs", blob)?;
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
        let mut lines: Vec<Vec<u8>> = Vec::new();
        for e in entries {
            lines.push(match &e.kind {
                Kind::Dir => [&b"d\t"[..], &e.path].concat(),
                Kind::Link(t) => [&b"l\t"[..], t, b"\t", &e.path].concat(),
                Kind::File(data, mode) => {
                    let blob = self.cache.put_blob(b"blobs", data)?;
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
        let tree = self.cache.put_blob(b"trees", &manifest)?;
        self.cache.put(b"downloads", &self.key(), format!("tree {}\n", hex(&tree)).as_bytes())
    }

    /// Gives the programs their binaries and fills the trees.
    fn deliver(&self, entries: &[Entry]) {
        for (path, program) in self.binaries.borrow().iter() {
            match entries.iter().find(|e| e.path == path.as_bytes()) {
                Some(Entry { kind: Kind::File(data, _), .. }) => program.set_binary(data),
                _ => panic!("download: {path} isn't a file in {}", self.url),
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
                    Kind::File(data, _) => {
                        ram.file(at, data);
                    }
                }
            }
            later.fill(ram);
        }
    }

    /// Checks what the fetcher wrote, stores it as a blob, unpacks it.
    fn unpack_download(&self) -> Vec<Entry> {
        let root = self.fetcher.root;
        let node = root.lookup(b"out/archive").unwrap_or_else(|_| panic!("download: the fetcher wrote no /out/archive"));
        let archive = root.contents(node).unwrap_or(b"");
        let got = sha256(archive);
        if got != self.sha256 {
            panic!("download: {} has SHA-256 {}, not the pinned {}", self.url, hex(&got), hex(&self.sha256));
        }
        crate::klog!("download: {} ({} MB), SHA-256 matches", self.url, archive.len() >> 20);
        if let Err(e) = self.cache.put(b"blobs", hex(&self.sha256).as_bytes(), archive) {
            crate::klog!("download: storing the archive failed: errno {}", e.0);
        }
        let entries = untar(&gunzip_stream(archive), self);
        let _ = root.unlink(b"out/archive"); // its memory goes back
        entries
    }

    /// The archive from the cache's blobs (checked), unpacked.
    fn unpack_cached_archive(&self) -> Option<Vec<Entry>> {
        let archive = self.cache.get_blob(b"blobs", hex(&self.sha256).as_bytes())?;
        crate::klog!("download: {} ({} MB) from the cache, unpacking", self.url, archive.len() >> 20);
        Some(untar(&gunzip_stream(&archive), self))
    }

    /// Stores what was unpacked (a failure only costs time next boot),
    /// gives it out.
    fn finish(&self, entries: &[Entry]) {
        if let Err(e) = self.store(entries) {
            crate::klog!("download: storing in the cache failed: errno {}", e.0);
        }
        self.deliver(entries);
        self.phase.set(Phase::Done);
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

pub(crate) fn leak(v: Vec<u8>) -> &'static [u8] {
    Box::leak(v.into_boxed_slice())
}

pub(crate) fn leak_str(b: &[u8]) -> &'static str {
    Box::leak(String::from_utf8_lossy(b).into_owned().into_boxed_str())
}

/// A copy of `data` in page-aligned memory that stays (a binary: the ELF
/// loader maps its pages in place).
fn aligned_copy(data: &[u8]) -> &'static [u8] {
    let out = aligned(data.len());
    out.copy_from_slice(data);
    out
}

fn aligned(len: usize) -> &'static mut [u8] {
    let addr = crate::mmu::alloc_contiguous(len.max(1)).expect("download: out of memory for a binary");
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
    /// Calls `f` with every piece of the decompressed data.
    fn for_each(&self, mut f: impl FnMut(&[u8])) {
        use miniz_oxide::inflate::stream::{InflateState, inflate};
        use miniz_oxide::{DataFormat, MZFlush, MZStatus};
        let d = self.data;
        assert!(d.len() > 18 && d[0] == 0x1f && d[1] == 0x8b && d[2] == 8, "download: not a gzip file");
        let flags = d[3];
        let mut at = 10;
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
        let mut out = alloc::vec![0u8; 256 << 10];
        loop {
            let r = inflate(&mut state, &d[at..], &mut out, MZFlush::None);
            at += r.bytes_consumed;
            f(&out[..r.bytes_written]);
            match r.status {
                Ok(MZStatus::StreamEnd) => return,
                Ok(_) if r.bytes_consumed == 0 && r.bytes_written == 0 => panic!("download: the gzip data ends early"),
                Ok(_) => {}
                Err(e) => panic!("download: bad gzip data ({e:?})"),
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
fn untar(gz: &Gunzip, dl: &Download) -> Vec<Entry> {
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
    crate::klog!("download: unpacked {} entries", entries.len());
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

use crate::sys::fs::read_only::{pax_records, tar_number};

impl Subsystem for Download {
    fn keeps_alive(&self) -> bool {
        // The names of the fetcher's hosts come from the network (DNS).
        self.phase.get() == Phase::Fetch && self.fetcher.waits_for_net()
    }

    fn idle(&self) -> bool {
        match self.phase.get() {
            Phase::Lookup => {
                if let Some(entries) = self.from_cache() {
                    crate::klog!("download: {} from the cache", self.url);
                    self.deliver(&entries);
                    self.phase.set(Phase::Done);
                    return true;
                }
                if let Some(entries) = self.unpack_cached_archive() {
                    self.finish(&entries);
                    return true;
                }
                assert!(self.fetcher.is_set(), "download: {} isn't in the cache and has no fetcher", self.url);
                crate::klog!("download: fetching {}", self.url);
                self.fetcher.want(self.url, "/out/archive".into());
                self.phase.set(Phase::Fetch);
                self.idle()
            }
            Phase::Fetch => match self.fetcher.poll(self.url) {
                FetchState::Waiting => false,
                FetchState::Started => true,
                FetchState::Finished => {
                    let entries = self.unpack_download();
                    self.finish(&entries);
                    true
                }
            },
            Phase::Done => false,
        }
    }
}

/// A file system filled later: a `Ram` swapped in once unpacked; read-only.
pub struct Later {
    ram: Cell<&'static Ram>,
}

impl Later {
    /// Empty until [`fill`](Self::fill)ed. Lives for the rest of the run.
    pub(crate) fn new() -> &'static Later {
        Box::leak(Box::new(Later { ram: Cell::new(Ram::new()) }))
    }

    pub(crate) fn fill(&self, ram: &'static Ram) {
        self.ram.set(ram);
    }
}

impl FileSystem for Later {
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        self.ram.get().lookup(path)
    }
    fn stat(&self, node: usize) -> Stat {
        self.ram.get().stat(node)
    }
    fn open(&'static self, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
        if access.write {
            return Err(Errno::EROFS);
        }
        self.ram.get().open(node, access)
    }
    fn contents(&self, node: usize) -> Option<&'static [u8]> {
        self.ram.get().contents(node)
    }
    fn read_only(&self) -> bool {
        true
    }
    fn readlink(&self, node: usize) -> Option<&'static [u8]> {
        self.ram.get().readlink(node)
    }
    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        self.ram.get().children(node)
    }
    fn rename(&self, _ctx: &mut Ctx, _from: &[u8], _to: &[u8]) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }
}
