//! Host directories as Merkle trees (`purebin_host::host_dir!`): xtask
//! hashes each directory a kernel declares, writes every directory's
//! listing as an object named by its hash (`target/purebin-cache/host-trees`,
//! kept: the same listing is written once), and each directory's root hash
//! in a file named by its 9P tag (in the boot's temporary directory).
//! FSEvents tells it what changes while the kernel runs: it hashes again
//! what changed, writes the new listings, then the new root. The kernel
//! reads both over 9P (`pbtrees`, `pbroots`; `purebin-host`'s `dir.rs`)
//! and the files' bytes from the directory itself, checked against their
//! hashes.
//!
//! A directory's hash is `purebin_posix::fs::Tree`'s: SHA-256 of `d\0` and,
//! per entry sorted by name, the name, `\0` and the entry's hash; a file's
//! of `fx\0` (any `x` bit) or `f-\0` and its bytes' SHA-256; a link's of
//! `l\0` and its target. A listing has a line per entry, sorted by name,
//! fields separated by tabs (`\`, tab and newline in names and targets
//! escaped as `\\`, `\t`, `\n`): `f name x|- size sha256`, `d name hash`,
//! `l name target`. Other kinds (sockets, pipes) and what can't be read
//! are left out.
//!
//! A file's hash is kept by path, with its inode, size, mtime and ctime
//! (`target/purebin-cache/host-hashes`): hashed again only if one of those
//! changed. Shortcuts: listings are never deleted; a change FSEvents
//! reports late (its latency, 10 ms) can be missed by a program that
//! exits right after it (its result stands until the root changes).

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsString, c_void};
use std::fs::Metadata;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// The directories being watched; stops watching and saves the hashes on
/// drop.
pub struct Watched {
    streams: Vec<Stream>,
    hashes: Arc<Mutex<Hashes>>,
}

/// Hashes the shared directories (each with its 9P tag), writes their
/// listings into `cache_dir`'s `host-trees` and their roots into `tmp`'s
/// `roots`, and watches them. Returns the two directories to share.
pub fn start(shares: &[(PathBuf, String)], cache_dir: &Path, tmp: &Path) -> Result<(Watched, PathBuf, PathBuf), String> {
    let objects = cache_dir.join("host-trees");
    let roots = tmp.join("roots");
    for d in [&objects, &roots] {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let hashes = Arc::new(Mutex::new(Hashes::load(cache_dir.join("host-hashes"))));
    let mut streams = Vec::new();
    for (dir, tag) in shares {
        let share = Arc::new(Share { dir: dir.clone(), root_file: roots.join(tag), objects: objects.clone(), tree: Mutex::new(Node::empty()), hashes: hashes.clone() });
        // Watching starts before the scan (its events wait for the lock):
        // nothing changed meanwhile is missed.
        let mut tree = share.tree.lock().unwrap();
        streams.push(Stream::start(share.clone())?);
        let t = Instant::now();
        let (scanned, hashed) = scan(dir, &hashes);
        *tree = scanned;
        let (files, bytes) = tree.count();
        share.publish(&mut tree)?;
        eprintln!(
            "[xtask] host directory {}: {files} files, {} MB ({} MB hashed) in {:.1} s",
            dir.display(),
            bytes >> 20,
            hashed >> 20,
            t.elapsed().as_secs_f64()
        );
    }
    hashes.lock().unwrap().save();
    Ok((Watched { streams, hashes }, objects, roots))
}

impl Drop for Watched {
    fn drop(&mut self) {
        self.streams.clear();
        self.hashes.lock().unwrap().save();
    }
}

/// A shared directory: its tree as last published.
struct Share {
    dir: PathBuf,
    root_file: PathBuf,
    objects: PathBuf,
    tree: Mutex<Node>,
    hashes: Arc<Mutex<Hashes>>,
}

impl Share {
    /// Writes the listings of directories changed since the last time,
    /// then the root's hash.
    fn publish(&self, tree: &mut Node) -> Result<(), String> {
        let root = tree.hash(&self.objects)?;
        write_new(&self.root_file, format!("{}\n", hex(&root)).as_bytes(), true)
    }

    /// FSEvents' paths (with their flags): each hashed again, then the
    /// root published.
    fn changed(&self, events: Vec<(PathBuf, u32)>) {
        let mut tree = self.tree.lock().unwrap();
        let mut hashes = self.hashes.lock().unwrap();
        for (path, flags) in events {
            let Ok(rel) = path.strip_prefix(&self.dir) else { continue };
            let names: Vec<OsString> = rel.iter().map(|c| c.to_os_string()).collect();
            // Dropped events, or the directory itself moved: all again.
            let all = flags & (MUST_SCAN_SUB_DIRS | USER_DROPPED | KERNEL_DROPPED | ROOT_CHANGED) != 0;
            let whole = all || flags & (ITEM_CREATED | ITEM_REMOVED | ITEM_RENAMED) != 0;
            let names = if all { Vec::new() } else { names };
            tree.resync(&self.dir, &names, whole, &mut hashes);
        }
        drop(hashes);
        if let Err(e) = self.publish(&mut tree) {
            eprintln!("[xtask] host directory {}: {e}", self.dir.display());
        }
    }
}

enum Node {
    File { exec: bool, size: u64, sha: [u8; 32] },
    Link(Vec<u8>),
    /// Its entries, and its hash once computed (cleared when one changes).
    Dir { entries: BTreeMap<Vec<u8>, Node>, hash: Option<[u8; 32]> },
}

impl Node {
    fn empty() -> Node {
        Node::Dir { entries: BTreeMap::new(), hash: None }
    }

    /// Files and their bytes under it.
    fn count(&self) -> (u64, u64) {
        match self {
            Node::File { size, .. } => (1, *size),
            Node::Link(_) => (0, 0),
            Node::Dir { entries, .. } => entries.values().map(Node::count).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1)),
        }
    }

    /// Its hash; a directory's listing written to `objects` when computed.
    fn hash(&mut self, objects: &Path) -> Result<[u8; 32], String> {
        Ok(match self {
            Node::File { exec, sha, .. } => digest(&[if *exec { b"fx\0" } else { b"f-\0" }, sha]),
            Node::Link(target) => digest(&[b"l\0", target]),
            Node::Dir { entries, hash } => {
                if let Some(h) = hash {
                    return Ok(*h);
                }
                let mut h = Sha256::new();
                h.update(b"d\0");
                let mut listing = Vec::new();
                for (name, e) in entries.iter_mut() {
                    let eh = e.hash(objects)?;
                    h.update(name);
                    h.update(b"\0");
                    h.update(eh);
                    match e {
                        Node::File { exec, size, sha } => {
                            listing.extend_from_slice(b"f\t");
                            escape(name, &mut listing);
                            listing.extend_from_slice(format!("\t{}\t{size}\t{}\n", if *exec { "x" } else { "-" }, hex(sha)).as_bytes());
                        }
                        Node::Dir { .. } => {
                            listing.extend_from_slice(b"d\t");
                            escape(name, &mut listing);
                            listing.extend_from_slice(format!("\t{}\n", hex(&eh)).as_bytes());
                        }
                        Node::Link(target) => {
                            listing.extend_from_slice(b"l\t");
                            escape(name, &mut listing);
                            listing.push(b'\t');
                            escape(target, &mut listing);
                            listing.push(b'\n');
                        }
                    }
                }
                let hash_now: [u8; 32] = h.finalize().into();
                write_new(&objects.join(hex(&hash_now)), &listing, false)?;
                *hash = Some(hash_now);
                hash_now
            }
        })
    }

    /// Takes what is at `names` (under `base`) again: the whole subtree if
    /// `whole`, else (a directory it has) only its names, new ones whole.
    /// What is missing on the way is taken whole.
    fn resync(&mut self, base: &Path, names: &[OsString], whole: bool, hashes: &mut Hashes) {
        let mut path = base.to_path_buf();
        let mut node = self;
        for (i, name) in names.iter().enumerate() {
            let Node::Dir { entries, hash } = node else {
                // A file where a directory is now.
                *node = std::fs::symlink_metadata(&path).ok().and_then(|m| build(&path, &m, hashes)).unwrap_or_else(Node::empty);
                return;
            };
            *hash = None;
            path.push(name);
            let key = name.as_bytes().to_vec();
            let last = i == names.len() - 1;
            if !entries.contains_key(&key) || (last && whole) {
                match std::fs::symlink_metadata(&path).ok().and_then(|m| build(&path, &m, hashes)) {
                    Some(n) => entries.insert(key, n),
                    None => entries.remove(&key),
                };
                return;
            }
            node = entries.get_mut(&key).unwrap();
        }
        let meta = std::fs::symlink_metadata(&path);
        match (node, meta) {
            (Node::Dir { entries, hash }, Ok(m)) if m.is_dir() && !whole => {
                // Its names again: new ones taken, gone ones dropped.
                *hash = None;
                let Ok(list) = std::fs::read_dir(&path) else { return };
                let now: Vec<Vec<u8>> = list.filter_map(|e| e.ok()).map(|e| e.file_name().into_vec()).collect();
                entries.retain(|n, _| now.contains(n));
                for n in now {
                    if !entries.contains_key(&n) {
                        let p = path.join(OsString::from_vec(n.clone()));
                        if let Some(child) = std::fs::symlink_metadata(&p).ok().and_then(|m| build(&p, &m, hashes)) {
                            entries.insert(n, child);
                        }
                    }
                }
            }
            (node, Ok(m)) => {
                // Changed in place (a file), or taken whole: the root
                // stays a directory.
                let new = build(&path, &m, hashes);
                *node = match new {
                    Some(n) if !names.is_empty() || matches!(n, Node::Dir { .. }) => n,
                    _ => Node::empty(),
                };
            }
            (node, Err(_)) => *node = Node::empty(), // only the root gets here: it's gone
        }
    }
}

/// What is at `path` (with its metadata, not following a link), files
/// hashed unless their hash is kept.
fn build(path: &Path, meta: &Metadata, hashes: &mut Hashes) -> Option<Node> {
    let ft = meta.file_type();
    if ft.is_symlink() {
        return std::fs::read_link(path).ok().map(|t| Node::Link(t.into_os_string().into_vec()));
    }
    if ft.is_dir() {
        let mut entries = BTreeMap::new();
        for e in std::fs::read_dir(path).ok()?.filter_map(|e| e.ok()) {
            let p = e.path();
            if let Some(n) = std::fs::symlink_metadata(&p).ok().and_then(|m| build(&p, &m, hashes)) {
                entries.insert(e.file_name().into_vec(), n);
            }
        }
        return Some(Node::Dir { entries, hash: None });
    }
    if !ft.is_file() {
        return None;
    }
    let sha = hashes.get(path, meta)?;
    Some(Node::File { exec: meta.mode() & 0o111 != 0, size: meta.len(), sha })
}

/// What a scan found in a directory.
enum Item {
    File { exec: bool, size: u64, sha: [u8; 32] },
    Link(Vec<u8>),
    Dir,
}

/// The tree of `dir`, walked and hashed by as many threads as there are
/// CPUs (files hashed unless their hash is kept). Returns the bytes
/// hashed too.
fn scan(dir: &Path, hashes: &Mutex<Hashes>) -> (Node, u64) {
    // Directories to read, and how many are being read.
    let todo = Mutex::new((vec![dir.to_path_buf()], 0usize));
    let more = std::sync::Condvar::new();
    let listings: Mutex<HashMap<PathBuf, Vec<(Vec<u8>, Item)>>> = Mutex::new(HashMap::new());
    let hashed = std::sync::atomic::AtomicU64::new(0);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let d = {
                        let mut t = todo.lock().unwrap();
                        loop {
                            if let Some(d) = t.0.pop() {
                                t.1 += 1;
                                break Some(d);
                            }
                            if t.1 == 0 {
                                break None;
                            }
                            t = more.wait(t).unwrap();
                        }
                    };
                    let Some(d) = d else {
                        more.notify_all();
                        return;
                    };
                    let mut items = Vec::new();
                    let mut subdirs = Vec::new();
                    let list = std::fs::read_dir(&d);
                    let readable = list.is_ok();
                    for e in list.into_iter().flatten().filter_map(|e| e.ok()) {
                        let p = e.path();
                        let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
                        let ft = m.file_type();
                        let item = if ft.is_symlink() {
                            let Ok(t) = std::fs::read_link(&p) else { continue };
                            Item::Link(t.into_os_string().into_vec())
                        } else if ft.is_dir() {
                            subdirs.push(p);
                            Item::Dir
                        } else if ft.is_file() {
                            let kept = hashes.lock().unwrap().kept(&p, &m);
                            let sha = match kept {
                                Some(sha) => sha,
                                None => {
                                    let Some((stamp, sha)) = hash_file(&p) else { continue };
                                    hashed.fetch_add(stamp.size, std::sync::atomic::Ordering::Relaxed);
                                    hashes.lock().unwrap().map.insert(p, (stamp, sha));
                                    sha
                                }
                            };
                            Item::File { exec: m.mode() & 0o111 != 0, size: m.len(), sha }
                        } else {
                            continue;
                        };
                        items.push((e.file_name().into_vec(), item));
                    }
                    if readable {
                        listings.lock().unwrap().insert(d, items);
                    }
                    let mut t = todo.lock().unwrap();
                    t.0.extend(subdirs);
                    t.1 -= 1;
                    more.notify_all();
                }
            });
        }
    });
    fn assemble(dir: &Path, listings: &mut HashMap<PathBuf, Vec<(Vec<u8>, Item)>>) -> Option<Node> {
        let items = listings.remove(dir)?;
        let mut entries = BTreeMap::new();
        for (name, item) in items {
            let node = match item {
                Item::File { exec, size, sha } => Node::File { exec, size, sha },
                Item::Link(t) => Node::Link(t),
                Item::Dir => {
                    let Some(n) = assemble(&dir.join(OsString::from_vec(name.clone())), listings) else { continue };
                    n
                }
            };
            entries.insert(name, node);
        }
        Some(Node::Dir { entries, hash: None })
    }
    let node = assemble(dir, &mut listings.into_inner().unwrap()).unwrap_or_else(Node::empty);
    (node, hashed.into_inner())
}

/// What says a file is unchanged since it was hashed.
#[derive(Clone, Copy, PartialEq)]
struct Stamp {
    ino: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl Stamp {
    fn of(m: &Metadata) -> Stamp {
        Stamp { ino: m.ino(), size: m.size(), mtime: (m.mtime(), m.mtime_nsec()), ctime: (m.ctime(), m.ctime_nsec()) }
    }
}

/// A file's bytes' SHA-256, with its stamp from before and after reading
/// it (the same: it didn't change meanwhile).
fn hash_file(path: &Path) -> Option<(Stamp, [u8; 32])> {
    use std::io::Read;
    for _ in 0..3 {
        let before = Stamp::of(&std::fs::symlink_metadata(path).ok()?);
        let mut f = std::fs::File::open(path).ok()?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        if Stamp::of(&f.metadata().ok()?) == before {
            return Some((before, h.finalize().into()));
        }
    }
    None
}

/// Files' hashes by path, with their stamps (`host-hashes`: a line per
/// file, `ino size mtime mtime_ns ctime ctime_ns sha256 path`).
struct Hashes {
    file: PathBuf,
    map: HashMap<PathBuf, (Stamp, [u8; 32])>,
}

impl Hashes {
    fn load(file: PathBuf) -> Hashes {
        let mut map = HashMap::new();
        let text = std::fs::read(&file).unwrap_or_default();
        for line in text.split(|&b| b == b'\n') {
            let mut f = line.splitn(8, |&b| b == b' ');
            let mut num = || std::str::from_utf8(f.next()?).ok()?.parse::<i64>().ok();
            let (Some(ino), Some(size), Some(mt), Some(mtn), Some(ct), Some(ctn)) = (num(), num(), num(), num(), num(), num()) else { continue };
            let (Some(sha), Some(path)) = (f.next().and_then(unhex), f.next()) else { continue };
            let stamp = Stamp { ino: ino as u64, size: size as u64, mtime: (mt, mtn), ctime: (ct, ctn) };
            map.insert(PathBuf::from(OsString::from_vec(path.to_vec())), (stamp, sha));
        }
        Hashes { file, map }
    }

    fn save(&self) {
        let mut out = Vec::new();
        for (p, (s, sha)) in &self.map {
            let p = p.as_os_str().as_bytes();
            if p.contains(&b'\n') {
                continue;
            }
            out.extend_from_slice(format!("{} {} {} {} {} {} {} ", s.ino, s.size, s.mtime.0, s.mtime.1, s.ctime.0, s.ctime.1, hex(sha)).as_bytes());
            out.extend_from_slice(p);
            out.push(b'\n');
        }
        let _ = write_new(&self.file, &out, true);
    }

    /// The kept hash of `path`, if it's unchanged.
    fn kept(&self, path: &Path, meta: &Metadata) -> Option<[u8; 32]> {
        self.map.get(path).filter(|(s, _)| *s == Stamp::of(meta)).map(|(_, sha)| *sha)
    }

    /// The hash of `path`: kept, else computed (and kept).
    fn get(&mut self, path: &Path, meta: &Metadata) -> Option<[u8; 32]> {
        if let Some(sha) = self.kept(path, meta) {
            return Some(sha);
        }
        let (stamp, sha) = hash_file(path)?;
        self.map.insert(path.to_path_buf(), (stamp, sha));
        Some(sha)
    }
}

/// Writes `file` through a temporary file and a rename (readers see the
/// old or the new contents); unless `replace`, not if it exists.
fn write_new(file: &Path, data: &[u8], replace: bool) -> Result<(), String> {
    if !replace && file.exists() {
        return Ok(());
    }
    // A name of its own: other threads and processes write the same files.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = file.with_file_name(format!(".{}.{}.{n}", file.file_name().unwrap().to_string_lossy(), std::process::id()));
    std::fs::write(&tmp, data).and_then(|()| std::fs::rename(&tmp, file)).map_err(|e| format!("{}: {e}", file.display()))
}

fn digest(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

fn escape(s: &[u8], out: &mut Vec<u8>) {
    for &b in s {
        match b {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b'\n' => out.extend_from_slice(b"\\n"),
            _ => out.push(b),
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &[u8]) -> Option<[u8; 32]> {
    let s = std::str::from_utf8(s).ok()?;
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

// FSEvents (CoreServices), on a dispatch queue of its own.

const MUST_SCAN_SUB_DIRS: u32 = 0x1;
const USER_DROPPED: u32 = 0x2;
const KERNEL_DROPPED: u32 = 0x4;
const ROOT_CHANGED: u32 = 0x20;
const ITEM_CREATED: u32 = 0x100;
const ITEM_REMOVED: u32 = 0x200;
const ITEM_RENAMED: u32 = 0x800;

const NO_DEFER: u32 = 0x2;
const WATCH_ROOT: u32 = 0x4;
const FILE_EVENTS: u32 = 0x10;
const SINCE_NOW: u64 = u64::MAX;
const UTF8: u32 = 0x0800_0100;

#[repr(C)]
struct Context {
    version: isize,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    describe: *const c_void,
}

type Callback = extern "C" fn(*const c_void, *mut c_void, usize, *mut c_void, *const u32, *const u64);

#[link(name = "CoreServices", kind = "framework")]
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: c_void;
    fn CFStringCreateWithBytes(alloc: *const c_void, bytes: *const u8, len: isize, encoding: u32, external: u8) -> *const c_void;
    fn CFArrayCreate(alloc: *const c_void, values: *const *const c_void, n: isize, callbacks: *const c_void) -> *const c_void;
    fn CFRelease(cf: *const c_void);
    fn FSEventStreamCreate(alloc: *const c_void, cb: Callback, ctx: *mut Context, paths: *const c_void, since: u64, latency: f64, flags: u32) -> *mut c_void;
    fn FSEventStreamSetDispatchQueue(stream: *mut c_void, queue: *mut c_void);
    fn FSEventStreamStart(stream: *mut c_void) -> u8;
    fn FSEventStreamStop(stream: *mut c_void);
    fn FSEventStreamInvalidate(stream: *mut c_void);
    fn FSEventStreamRelease(stream: *mut c_void);
    fn dispatch_queue_create(label: *const u8, attr: *const c_void) -> *mut c_void;
    fn dispatch_release(object: *mut c_void);
}

/// An FSEvents stream over a share's directory, stopped on drop.
struct Stream {
    stream: *mut c_void,
    queue: *mut c_void,
    share: *const Share,
}

extern "C" fn on_events(_: *const c_void, info: *mut c_void, n: usize, paths: *mut c_void, flags: *const u32, _: *const u64) {
    // SAFETY: FSEvents passes `n` C strings and flags; `info` is the
    // share, alive until the stream is invalidated.
    let share = unsafe { &*(info as *const Share) };
    let paths = paths as *const *const std::ffi::c_char;
    let events = (0..n)
        .map(|i| unsafe {
            let p = std::ffi::CStr::from_ptr(*paths.add(i));
            (PathBuf::from(std::ffi::OsStr::from_bytes(p.to_bytes())), *flags.add(i))
        })
        .collect();
    share.changed(events);
}

impl Stream {
    fn start(share: Arc<Share>) -> Result<Stream, String> {
        let dir = share.dir.as_os_str().as_bytes().to_vec();
        let share = Arc::into_raw(share);
        // SAFETY: CoreFoundation and FSEvents calls with valid arguments;
        // the stream holds `share` until dropped.
        unsafe {
            let s = CFStringCreateWithBytes(std::ptr::null(), dir.as_ptr(), dir.len() as isize, UTF8, 0);
            let paths = CFArrayCreate(std::ptr::null(), &s, 1, &raw const kCFTypeArrayCallBacks);
            CFRelease(s);
            let mut ctx = Context { version: 0, info: share as *mut c_void, retain: std::ptr::null(), release: std::ptr::null(), describe: std::ptr::null() };
            let stream = FSEventStreamCreate(std::ptr::null(), on_events, &mut ctx, paths, SINCE_NOW, 0.01, NO_DEFER | WATCH_ROOT | FILE_EVENTS);
            CFRelease(paths);
            if stream.is_null() {
                drop(Arc::from_raw(share));
                return Err(format!("watching {}: FSEventStreamCreate failed", String::from_utf8_lossy(&dir)));
            }
            let queue = dispatch_queue_create(c"purebin.host-tree".as_ptr() as *const u8, std::ptr::null());
            FSEventStreamSetDispatchQueue(stream, queue);
            if FSEventStreamStart(stream) == 0 {
                return Err(format!("watching {}: FSEventStreamStart failed", String::from_utf8_lossy(&dir)));
            }
            Ok(Stream { stream, queue, share })
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: the stream and queue made in `start`; after
        // invalidation no callback runs, so the share can go.
        unsafe {
            FSEventStreamStop(self.stream);
            FSEventStreamInvalidate(self.stream);
            FSEventStreamRelease(self.stream);
            dispatch_release(self.queue);
            drop(Arc::from_raw(self.share));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// After each edit, FSEvents brings the root to what a scan of the
    /// directory gives.
    #[test]
    fn edits_reach_the_root() {
        let base = std::env::temp_dir().join(format!("purebin-host-tree-{}", std::process::id()));
        let dir = base.join("d");
        fs::create_dir_all(dir.join("sub/deep")).unwrap();
        fs::write(dir.join("a.txt"), "a").unwrap();
        fs::write(dir.join("sub/deep/b.txt"), "b").unwrap();
        let dir = dir.canonicalize().unwrap();
        let (watched, objects, roots) = start(&[(dir.clone(), "t".into())], &base.join("cache"), &base.join("tmp")).unwrap();
        let scanned = || {
            let h = Mutex::new(Hashes { file: base.join("unused"), map: HashMap::new() });
            format!("{}\n", hex(&scan(&dir, &h).0.hash(&objects).unwrap()))
        };
        let edits: [(&str, &dyn Fn()); 7] = [
            ("file changed", &|| fs::write(dir.join("a.txt"), "a2").unwrap()),
            ("directories made", &|| {
                fs::create_dir_all(dir.join("new/inner")).unwrap();
                fs::write(dir.join("new/inner/c.txt"), "c").unwrap();
            }),
            ("directory renamed", &|| fs::rename(dir.join("sub"), dir.join("sub2")).unwrap()),
            ("directory removed", &|| fs::remove_dir_all(dir.join("sub2")).unwrap()),
            ("link made", &|| std::os::unix::fs::symlink("a.txt", dir.join("link")).unwrap()),
            ("x bit set", &|| {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(dir.join("a.txt"), fs::Permissions::from_mode(0o755)).unwrap()
            }),
            ("file replaced by a directory", &|| {
                fs::remove_file(dir.join("a.txt")).unwrap();
                fs::create_dir(dir.join("a.txt")).unwrap();
                fs::write(dir.join("a.txt/d.txt"), "d").unwrap();
            }),
        ];
        for (what, edit) in edits {
            let before = fs::read_to_string(roots.join("t")).unwrap();
            edit();
            let want = scanned();
            assert_ne!(before, want, "{what}: the scan didn't change");
            let t = Instant::now();
            while fs::read_to_string(roots.join("t")).unwrap() != want {
                assert!(t.elapsed().as_secs() < 5, "{what}: the root isn't the scan's");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        drop(watched);
        fs::remove_dir_all(&base).unwrap();
    }
}
