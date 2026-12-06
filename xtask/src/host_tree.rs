//! Host directories as Merkle trees (`purebin_host::host_dir!`): xtask
//! hashes each directory a kernel declares, writes every directory's
//! listing as an object named by its hash (`target/purebin-cache/host-trees`,
//! kept: the same listing is written once), and each directory's root hash
//! in a file named by its 9P tag (in the boot's temporary directory).
//! FSEvents (through `notify`) tells it what changes while the kernel
//! runs: it hashes again what changed, writes the new listings, then the
//! new root. The kernel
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
//! A directory may have only some of its files: those a command the
//! kernel names prints (its [`Lister`], e.g. `git ls-files` for
//! `host_dir!(.., git_files)`), run in the directory; directories with
//! none of them aren't there. xtask knows nothing of what the command
//! is: it runs it, as it runs a kernel's build scripts.
//!
//! Both kinds go one way: a listing of paths (the command's, or a walk of
//! the directory by several threads), then the files hashed in parallel
//! and put into the tree. On a change, what is at each path that changed
//! is listed again and replaces what was there (everything, after dropped
//! events, or when a changed path matches one of the lister's patterns).
//!
//! `xtask run` begins the scan before it builds the kernel, for the
//! directories its last build declared ([`begin`]): taken if the new
//! build declares the same, else done again.
//!
//! A file's hash is kept by path, with its inode, size, mtime and ctime
//! (`target/purebin-cache/host-hashes`): hashed again only if one of those
//! changed. Shortcuts: listings are never deleted; a change FSEvents
//! reports late (its latency, 10 ms) can be missed by a program that
//! exits right after it (its result stands until the root changes).

use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use sha2::{Digest, Sha256};

use crate::hex;

/// A host directory a kernel declares: where, its 9P tag, and, with only
/// some of its files, what lists them.
#[derive(Clone, PartialEq)]
pub(crate) struct Dir {
    pub path: PathBuf,
    pub tag: String,
    pub lister: Option<Lister>,
}

/// The command a kernel names to list a directory's files.
#[derive(Clone, PartialEq)]
pub(crate) struct Lister {
    /// The command and its arguments; run in the directory, it prints the
    /// files' paths (relative), each ended by NUL. For some paths only,
    /// they are appended, each after `path_prefix`.
    pub argv: Vec<String>,
    pub path_prefix: Vec<u8>,
    /// A change at a path one of these matches lists everything again
    /// (`*`: any bytes within a name, `**/`: any directories, a final
    /// `/**`: anything under).
    pub relist: Vec<Vec<u8>>,
}

/// The directories being watched; stops watching and saves the hashes on
/// drop.
pub(crate) struct Watched {
    /// Each directory's watcher, and the thread applying its events (it
    /// ends once the watcher is dropped).
    watchers: Vec<(notify::RecommendedWatcher, std::thread::JoinHandle<()>)>,
    hashes: Arc<Mutex<Hashes>>,
}

/// The directories being watched, hashed, their roots not written yet.
struct Scanned {
    watched: Watched,
    shares: Vec<Arc<Share>>,
    objects: PathBuf,
}

/// A scan begun before the kernel was built ([`begin`]), of the
/// directories it was for.
type Early = (Vec<Dir>, std::thread::JoinHandle<Result<Scanned, String>>);

static EARLY: Mutex<Option<Early>> = Mutex::new(None);

/// Begins hashing and watching `shares` in the background (those the
/// kernel's last build declared, while it's built again): [`start`] takes
/// the result if the kernel declares the same.
pub(crate) fn begin(shares: Vec<Dir>, cache_dir: &Path) {
    let (s, cache_dir) = (shares.clone(), cache_dir.to_path_buf());
    let thread = std::thread::spawn(move || scan_all(&s, &cache_dir));
    *EARLY.lock().unwrap() = Some((shares, thread));
}

/// Hashes the shared directories (each with its 9P tag), writes their
/// listings into `cache_dir`'s `host-trees` and their roots into `tmp`'s
/// `roots`, and watches them. Returns the two directories to share.
pub(crate) fn start(
    shares: &[Dir],
    cache_dir: &Path,
    tmp: &Path,
) -> Result<(Watched, PathBuf, PathBuf), String> {
    let early = EARLY.lock().unwrap().take();
    let scanned = match early {
        Some((s, thread)) if s == shares => thread
            .join()
            .map_err(|_| "host directories: the scan panicked".to_string())?,
        // Not those (or none): stopped, and done now.
        other => {
            drop(other.map(|(_, thread)| thread.join()));
            scan_all(shares, cache_dir)
        }
    }?;
    let roots = tmp.join("roots");
    std::fs::create_dir_all(&roots).map_err(|e| format!("{}: {e}", roots.display()))?;
    for (share, d) in scanned.shares.iter().zip(shares) {
        let mut tree = share.tree.lock().unwrap();
        *share.root_file.lock().unwrap() = Some(roots.join(&d.tag));
        share.publish(&mut tree)?;
    }
    Ok((scanned.watched, scanned.objects, roots))
}

/// Watches and hashes the shared directories, their listings written.
fn scan_all(shares: &[Dir], cache_dir: &Path) -> Result<Scanned, String> {
    let objects = cache_dir.join("host-trees");
    std::fs::create_dir_all(&objects).map_err(|e| format!("{}: {e}", objects.display()))?;
    let hashes = Arc::new(Mutex::new(Hashes::load(cache_dir.join("host-hashes"))));
    let mut watched = Watched {
        watchers: Vec::new(),
        hashes: hashes.clone(),
    };
    let mut all = Vec::new();
    for d in shares {
        let dir = &d.path;
        let share = Arc::new(Share {
            dir: dir.clone(),
            lister: d.lister.clone(),
            root_file: Mutex::new(None),
            objects: objects.clone(),
            tree: Mutex::new(Node::empty()),
            hashes: hashes.clone(),
        });
        // Watching starts before the scan (its events wait for the lock):
        // nothing changed meanwhile is missed.
        let mut tree = share.tree.lock().unwrap();
        watched.watchers.push(watch(share.clone())?);
        let t = Instant::now();
        let (scanned, hashed) = scan(dir, d.lister.as_ref(), &hashes)?;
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
        drop(tree);
        all.push(share);
    }
    hashes.lock().unwrap().save();
    Ok(Scanned {
        watched,
        shares: all,
        objects,
    })
}

impl Drop for Watched {
    fn drop(&mut self) {
        for (watcher, thread) in self.watchers.drain(..) {
            drop(watcher);
            let _ = thread.join();
        }
        self.hashes.lock().unwrap().save();
    }
}

/// A shared directory: its tree as last published.
struct Share {
    dir: PathBuf,
    /// What lists its files, if only some.
    lister: Option<Lister>,
    /// Where its root's hash is written, once the boot has a directory.
    root_file: Mutex<Option<PathBuf>>,
    objects: PathBuf,
    tree: Mutex<Node>,
    hashes: Arc<Mutex<Hashes>>,
}

impl Share {
    /// Writes the listings of directories changed since the last time,
    /// then the root's hash (once there's a file for it).
    fn publish(&self, tree: &mut Node) -> Result<(), String> {
        let root = tree.hash(&self.objects)?;
        match &*self.root_file.lock().unwrap() {
            Some(file) => write_new(file, format!("{}\n", hex(&root)).as_bytes(), true),
            None => Ok(()),
        }
    }

    /// The watcher's events: what is at the paths that changed listed and
    /// taken again (everything, after dropped events or a change at a path
    /// the lister's patterns match), then the root published.
    fn changed(&self, events: Vec<notify::Result<notify::Event>>) {
        let mut all = events
            .iter()
            .any(|e| e.as_ref().map_or(true, |e| e.need_rescan()));
        let mut paths: Vec<Vec<u8>> = Vec::new();
        for path in events.into_iter().flatten().flat_map(|e| e.paths) {
            let Ok(rel) = path.strip_prefix(&self.dir) else {
                continue;
            };
            let rel = rel.as_os_str().as_bytes().to_vec();
            all |= rel.is_empty()
                || self
                    .lister
                    .as_ref()
                    .is_some_and(|l| l.relist.iter().any(|g| glob(g, &rel)));
            paths.push(rel);
        }
        // Each path once, none under another; many at once: all.
        paths.sort();
        paths.dedup_by(|p, kept| under(p, kept));
        if all || paths.len() > 1000 {
            paths = vec![Vec::new()];
        }
        if paths.is_empty() {
            return;
        }
        let mut tree = self.tree.lock().unwrap();
        let found = match list(&self.dir, self.lister.as_ref(), &paths) {
            Ok(f) => f,
            Err(e) => return eprintln!("[xtask] host directory {}: {e}", self.dir.display()),
        };
        for p in &paths {
            if p.is_empty() {
                *tree = Node::empty();
            } else {
                // Only listed files: no directory without one.
                tree.put(p, None, self.lister.is_some());
            }
        }
        fill(&mut tree, &self.dir, found, &self.hashes);
        if let Err(e) = self.publish(&mut tree) {
            eprintln!("[xtask] host directory {}: {e}", self.dir.display());
        }
    }
}

/// Whether relative path `p` is `at` or under it (`at` empty: the root).
fn under(p: &[u8], at: &[u8]) -> bool {
    at.is_empty() || p == at || (p.starts_with(at) && p[at.len()] == b'/')
}

/// What a listing found at a path (relative to the directory), with its
/// metadata if the listing read it.
struct Found {
    path: Vec<u8>,
    meta: Option<Metadata>,
}

/// What is in `dir` at `paths` (relative; the root: empty): what `lister`
/// prints there, else everything (directories too).
fn list(dir: &Path, lister: Option<&Lister>, paths: &[Vec<u8>]) -> Result<Vec<Found>, String> {
    let Some(lister) = lister else {
        return Ok(walk(dir, paths));
    };
    let root = paths.iter().any(Vec::is_empty);
    Ok(listed(dir, lister, (!root).then_some(paths))?
        .into_iter()
        .map(|path| Found { path, meta: None })
        .collect())
}

/// The paths `lister` prints in `dir` (all, or at `paths`), sorted.
fn listed(dir: &Path, lister: &Lister, paths: Option<&[Vec<u8>]>) -> Result<Vec<Vec<u8>>, String> {
    let name = lister.argv.join(" ");
    let mut cmd = std::process::Command::new(&lister.argv[0]);
    cmd.current_dir(dir).args(&lister.argv[1..]);
    for p in paths.into_iter().flatten() {
        cmd.arg(OsString::from_vec([&lister.path_prefix[..], p].concat()));
    }
    let out = cmd.output().map_err(|e| format!("{name}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{name} in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let mut files: Vec<Vec<u8>> = out
        .stdout
        .split(|&b| b == 0)
        .filter(|f| !f.is_empty())
        .map(<[u8]>::to_vec)
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

/// Whether relative path `p` matches `pattern`: `*` any bytes but `/`,
/// `**/` any directories (none too), a final `**` anything.
fn glob(pattern: &[u8], p: &[u8]) -> bool {
    match pattern {
        [] => p.is_empty(),
        [b'*', b'*'] => true,
        [b'*', b'*', b'/', rest @ ..] => {
            glob(rest, p)
                || p.iter()
                    .enumerate()
                    .any(|(i, &c)| c == b'/' && glob(rest, &p[i + 1..]))
        }
        [b'*', rest @ ..] => (0..=p.len())
            .take_while(|&i| i == 0 || p[i - 1] != b'/')
            .any(|i| glob(rest, &p[i..])),
        [c, rest @ ..] => p.first() == Some(c) && glob(rest, &p[1..]),
    }
}

/// Everything at `paths` in `dir` (a directory, what's under it too),
/// walked by several threads.
fn walk(dir: &Path, paths: &[Vec<u8>]) -> Vec<Found> {
    let found = Mutex::new(Vec::new());
    // Directories to read, and how many are being read.
    let todo = Mutex::new((Vec::new(), 0usize));
    for p in paths {
        let Ok(m) = std::fs::symlink_metadata(dir.join(OsStr::from_bytes(p))) else {
            continue;
        };
        if m.is_dir() {
            todo.lock().unwrap().0.push(p.clone());
        }
        if !p.is_empty() {
            found.lock().unwrap().push(Found {
                path: p.clone(),
                meta: Some(m),
            });
        }
    }
    let more = std::sync::Condvar::new();
    std::thread::scope(|s| {
        for _ in 0..threads() {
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
                    let (mut items, mut subdirs) = (Vec::new(), Vec::new());
                    for e in std::fs::read_dir(dir.join(OsStr::from_bytes(&d)))
                        .into_iter()
                        .flatten()
                        .filter_map(|e| e.ok())
                    {
                        let Ok(m) = std::fs::symlink_metadata(e.path()) else {
                            continue;
                        };
                        let name = e.file_name().into_vec();
                        let path = if d.is_empty() {
                            name
                        } else {
                            [&d[..], b"/", &name[..]].concat()
                        };
                        if m.is_dir() {
                            subdirs.push(path.clone());
                        }
                        items.push(Found {
                            path,
                            meta: Some(m),
                        });
                    }
                    found.lock().unwrap().append(&mut items);
                    let mut t = todo.lock().unwrap();
                    t.0.append(&mut subdirs);
                    t.1 -= 1;
                    more.notify_all();
                }
            });
        }
    });
    found.into_inner().unwrap()
}

/// Puts what was `found` in `dir` into `tree`: files hashed in parallel
/// unless their hash is kept, links, directories (a submodule git lists:
/// empty). Returns the bytes hashed.
fn fill(tree: &mut Node, dir: &Path, mut found: Vec<Found>, hashes: &Mutex<Hashes>) -> u64 {
    // In path order: a directory before what's in it.
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found.dedup_by(|a, b| a.path == b.path);
    let hashed = std::sync::atomic::AtomicU64::new(0);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let nodes: Vec<Mutex<Option<Node>>> = found.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..threads() {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(f) = found.get(i) else { break };
                    *nodes[i].lock().unwrap() = node_at(
                        &dir.join(OsStr::from_bytes(&f.path)),
                        f.meta.as_ref(),
                        hashes,
                        &hashed,
                    );
                }
            });
        }
    });
    for (f, n) in found.iter().zip(nodes) {
        if let Some(n) = n.into_inner().unwrap() {
            tree.put(&f.path, Some(n), false);
        }
    }
    hashed.into_inner()
}

/// What is at `path` (`meta`: its metadata, if read): a file (hashed
/// unless its hash is kept), a link, or a directory (empty).
fn node_at(
    path: &Path,
    meta: Option<&Metadata>,
    hashes: &Mutex<Hashes>,
    hashed: &std::sync::atomic::AtomicU64,
) -> Option<Node> {
    let read;
    let m = match meta {
        Some(m) => m,
        None => {
            read = std::fs::symlink_metadata(path).ok()?;
            &read
        }
    };
    let ft = m.file_type();
    if ft.is_symlink() {
        return std::fs::read_link(path)
            .ok()
            .map(|t| Node::Link(t.into_os_string().into_vec()));
    }
    if ft.is_dir() {
        return Some(Node::empty());
    }
    if !ft.is_file() {
        return None;
    }
    let kept = hashes.lock().unwrap().kept(path, m);
    let sha = match kept {
        Some(sha) => sha,
        None => {
            let (stamp, sha) = hash_file(path)?;
            hashed.fetch_add(stamp.size, std::sync::atomic::Ordering::Relaxed);
            hashes
                .lock()
                .unwrap()
                .map
                .insert(path.to_path_buf(), (stamp, sha));
            sha
        }
    };
    Some(Node::File { size: m.len(), sha })
}

/// The tree of `dir` (only the files `lister` prints, if any). Returns the
/// bytes hashed too.
fn scan(
    dir: &Path,
    lister: Option<&Lister>,
    hashes: &Mutex<Hashes>,
) -> Result<(Node, u64), String> {
    let mut tree = Node::empty();
    let hashed = fill(&mut tree, dir, list(dir, lister, &[Vec::new()])?, hashes);
    Ok((tree, hashed))
}

/// Threads for a scan: not every CPU, as more stat no faster and slow the
/// kernel's build, which runs meanwhile (`begin`).
fn threads() -> usize {
    std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(8)
}

enum Node {
    File {
        size: u64,
        sha: [u8; 32],
    },
    Link(Vec<u8>),
    /// Its entries, and its hash once computed (cleared when one changes).
    Dir {
        entries: BTreeMap<Vec<u8>, Node>,
        hash: Option<[u8; 32]>,
    },
}

impl Node {
    fn empty() -> Node {
        Node::Dir {
            entries: BTreeMap::new(),
            hash: None,
        }
    }

    /// Puts `node` at `path` (relative, `/`-separated; `None`: removes
    /// what is there), directories made on the way, their hashes cleared;
    /// with `prune`, directories a removal leaves empty go too.
    fn put(&mut self, path: &[u8], node: Option<Node>, prune: bool) {
        let Node::Dir { entries, hash } = self else {
            return;
        };
        *hash = None;
        let (name, rest) = match path.iter().position(|&b| b == b'/') {
            Some(i) => (&path[..i], Some(&path[i + 1..])),
            None => (path, None),
        };
        let Some(rest) = rest else {
            match node {
                Some(n) => drop(entries.insert(name.to_vec(), n)),
                None => drop(entries.remove(name)),
            }
            return;
        };
        if node.is_none() && !matches!(entries.get(name), Some(Node::Dir { .. })) {
            return;
        }
        let child = entries.entry(name.to_vec()).or_insert_with(Node::empty);
        if !matches!(child, Node::Dir { .. }) {
            *child = Node::empty();
        }
        child.put(rest, node, prune);
        if prune && matches!(child, Node::Dir { entries, .. } if entries.is_empty()) {
            entries.remove(name);
        }
    }

    /// Files and their bytes under it.
    fn count(&self) -> (u64, u64) {
        match self {
            Node::File { size, .. } => (1, *size),
            Node::Link(_) => (0, 0),
            Node::Dir { entries, .. } => entries
                .values()
                .map(Node::count)
                .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1)),
        }
    }

    /// Its hash; a directory's listing written to `objects` when computed.
    fn hash(&mut self, objects: &Path) -> Result<[u8; 32], String> {
        Ok(match self {
            Node::File { sha, .. } => digest(&[b"f\0", sha]),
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
                        Node::File { size, sha } => {
                            listing.extend_from_slice(b"f\t");
                            escape(name, &mut listing);
                            listing
                                .extend_from_slice(format!("\t{size}\t{}\n", hex(sha)).as_bytes());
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
        Stamp {
            ino: m.ino(),
            size: m.size(),
            mtime: (m.mtime(), m.mtime_nsec()),
            ctime: (m.ctime(), m.ctime_nsec()),
        }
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
            let (Some(ino), Some(size), Some(mt), Some(mtn), Some(ct), Some(ctn)) =
                (num(), num(), num(), num(), num(), num())
            else {
                continue;
            };
            let (Some(sha), Some(path)) = (f.next().and_then(unhex), f.next()) else {
                continue;
            };
            let stamp = Stamp {
                ino: ino as u64,
                size: size as u64,
                mtime: (mt, mtn),
                ctime: (ct, ctn),
            };
            map.insert(
                PathBuf::from(OsString::from_vec(path.to_vec())),
                (stamp, sha),
            );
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
            out.extend_from_slice(
                format!(
                    "{} {} {} {} {} {} {} ",
                    s.ino,
                    s.size,
                    s.mtime.0,
                    s.mtime.1,
                    s.ctime.0,
                    s.ctime.1,
                    hex(sha)
                )
                .as_bytes(),
            );
            out.extend_from_slice(p);
            out.push(b'\n');
        }
        let _ = write_new(&self.file, &out, true);
    }

    /// The kept hash of `path`, if it's unchanged.
    fn kept(&self, path: &Path, meta: &Metadata) -> Option<[u8; 32]> {
        self.map
            .get(path)
            .filter(|(s, _)| *s == Stamp::of(meta))
            .map(|(_, sha)| *sha)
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
    let tmp = file.with_file_name(format!(
        ".{}.{}.{n}",
        file.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    std::fs::write(&tmp, data)
        .and_then(|()| std::fs::rename(&tmp, file))
        .map_err(|e| format!("{}: {e}", file.display()))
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

/// Watches a share's directory (`notify`: FSEvents on macOS, events per
/// file, 10 ms of latency); a thread applies its events in batches, what
/// came meanwhile at once.
fn watch(
    share: Arc<Share>,
) -> Result<(notify::RecommendedWatcher, std::thread::JoinHandle<()>), String> {
    use notify::Watcher;
    let (tx, rx) = std::sync::mpsc::channel();
    let config =
        notify::Config::default().with_fsevent_latency(std::time::Duration::from_millis(10));
    let mut watcher = notify::RecommendedWatcher::new(tx, config)
        .map_err(|e| format!("watching {}: {e}", share.dir.display()))?;
    watcher
        .watch(&share.dir, notify::RecursiveMode::Recursive)
        .map_err(|e| format!("watching {}: {e}", share.dir.display()))?;
    let thread = std::thread::spawn(move || {
        while let Ok(first) = rx.recv() {
            let mut events = vec![first];
            events.extend(rx.try_iter());
            share.changed(events);
        }
    });
    Ok((watcher, thread))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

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
        let (watched, objects, roots) = start(
            &[Dir {
                path: dir.clone(),
                tag: "t".into(),
                lister: None,
            }],
            &base.join("cache"),
            &base.join("tmp"),
        )
        .unwrap();
        let scanned = || {
            let h = Mutex::new(Hashes {
                file: base.join("unused"),
                map: HashMap::new(),
            });
            format!(
                "{}\n",
                hex(&scan(&dir, None, &h).unwrap().0.hash(&objects).unwrap())
            )
        };
        let edits: [(&str, &dyn Fn()); 6] = [
            ("file changed", &|| {
                fs::write(dir.join("a.txt"), "a2").unwrap()
            }),
            ("directories made", &|| {
                fs::create_dir_all(dir.join("new/inner")).unwrap();
                fs::write(dir.join("new/inner/c.txt"), "c").unwrap();
            }),
            ("directory renamed", &|| {
                fs::rename(dir.join("sub"), dir.join("sub2")).unwrap()
            }),
            ("directory removed", &|| {
                fs::remove_dir_all(dir.join("sub2")).unwrap()
            }),
            ("link made", &|| {
                std::os::unix::fs::symlink("a.txt", dir.join("link")).unwrap()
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
                assert!(
                    t.elapsed().as_secs() < 5,
                    "{what}: the root isn't the scan's"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        drop(watched);
        fs::remove_dir_all(&base).unwrap();
    }

    /// With only git's files: after each edit, the root is what git's
    /// listing of the directory gives (a file added in an ignored
    /// directory changes nothing).
    #[test]
    fn git_files_follow_git() {
        let base =
            std::env::temp_dir().join(format!("purebin-host-tree-git-{}", std::process::id()));
        let dir = base.join("d");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::create_dir_all(dir.join("ignored")).unwrap();
        fs::write(dir.join(".gitignore"), "ignored/\n").unwrap();
        fs::write(dir.join("a.txt"), "a").unwrap();
        fs::write(dir.join("sub/b.txt"), "b").unwrap();
        fs::write(dir.join("ignored/i.txt"), "i").unwrap();
        let dir = dir.canonicalize().unwrap();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["add", "a.txt"]);
        // `purebin_host::HostDir::git_files`'s.
        let lister = Lister {
            argv: [
                "env",
                "GIT_CONFIG_GLOBAL=/dev/null",
                "GIT_CONFIG_NOSYSTEM=1",
                "git",
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
                "--",
            ]
            .map(String::from)
            .to_vec(),
            path_prefix: b":(literal)".to_vec(),
            relist: [".git/index", ".git/info/**", "**/.gitignore"]
                .map(|g| g.as_bytes().to_vec())
                .to_vec(),
        };
        let (watched, objects, roots) = start(
            &[Dir {
                path: dir.clone(),
                tag: "t".into(),
                lister: Some(lister.clone()),
            }],
            &base.join("cache"),
            &base.join("tmp"),
        )
        .unwrap();
        let listed = || {
            let h = Mutex::new(Hashes {
                file: base.join("unused"),
                map: HashMap::new(),
            });
            format!(
                "{}\n",
                hex(&scan(&dir, Some(&lister), &h)
                    .unwrap()
                    .0
                    .hash(&objects)
                    .unwrap())
            )
        };
        let root = || fs::read_to_string(roots.join("t")).unwrap();
        assert_eq!(root(), listed());
        let edits: [(&str, bool, &dyn Fn()); 7] = [
            ("tracked file changed", true, &|| {
                fs::write(dir.join("a.txt"), "a2").unwrap()
            }),
            ("untracked file added", true, &|| {
                fs::write(dir.join("sub/new.txt"), "n").unwrap()
            }),
            ("file added in an ignored directory", false, &|| {
                fs::write(dir.join("ignored/j.txt"), "j").unwrap()
            }),
            (".gitignore no longer ignores it", true, &|| {
                fs::write(dir.join(".gitignore"), "").unwrap()
            }),
            (".gitignore ignores it again", true, &|| {
                fs::write(dir.join(".gitignore"), "ignored/\n").unwrap()
            }),
            ("an ignored file added to the index", true, &|| {
                git(&["add", "-f", "ignored/i.txt"])
            }),
            ("directory removed", true, &|| {
                fs::remove_dir_all(dir.join("sub")).unwrap()
            }),
        ];
        for (what, changes, edit) in edits {
            let before = root();
            edit();
            let want = listed();
            assert_eq!(
                before != want,
                changes,
                "{what}: the listing changed: {}",
                before != want
            );
            let t = Instant::now();
            while root() != want {
                assert!(
                    t.elapsed().as_secs() < 5,
                    "{what}: the root isn't git's listing"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        drop(watched);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn globs() {
        let m = |g: &str, p: &str| glob(g.as_bytes(), p.as_bytes());
        assert!(
            m("**/.gitignore", ".gitignore")
                && m("**/.gitignore", "a/b/.gitignore")
                && !m("**/.gitignore", "a/x.gitignore")
        );
        assert!(m(".git/info/**", ".git/info/exclude") && !m(".git/info/**", ".git/index"));
        assert!(m("*.rs", "main.rs") && !m("*.rs", "src/main.rs") && m("src/*.rs", "src/main.rs"));
        assert!(m(".git/index", ".git/index") && !m(".git/index", ".git/index.lock"));
    }
}
