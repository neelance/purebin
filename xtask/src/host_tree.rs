//! Host directories as Merkle trees (`purebin_host::host_dir!`). xtask
//! hashes each directory a kernel declares and keeps every directory's
//! listing in memory, by its hash, for the rest of the boot. FSEvents
//! (inotify on Linux, through `notify`) says what changes while the
//! kernel runs; xtask hashes again what changed, keeps the new listings,
//! then publishes the new root.
//!
//! The kernel's end is a virtio console port, whose other end is a Unix
//! socket in the boot's temporary directory ([`serve`]; the frames are
//! described in `purebin-host`'s `link.rs`). xtask sends every directory's
//! root when the kernel connects and each new one when it's published,
//! and answers requests: a listing by its hash; a file's bytes by their
//! hash and its path in a directory (by the directory's tag), read and
//! checked against the hash first, by several threads.
//!
//! A directory's hash is `purebin_posix::fs::Tree`'s: the SHA-256 of `d\0`
//! and, per entry sorted by name, the name, `\0` and the entry's hash. A
//! file's is the SHA-256 of `f\0` and its bytes' SHA-256; a link's of
//! `l\0` and its target. A listing has a line per entry, sorted by name,
//! its fields separated by tabs: `f name size sha256`, `d name hash`, or
//! `l name target`. `\`, tab and newline in names and targets are escaped
//! as `\\`, `\t`, `\n`. Other kinds (sockets, pipes) and what can't be
//! read are left out.
//!
//! A directory may have only some of its files: those a command the
//! kernel names (its [`Lister`], e.g. `git ls-files` for `host_dir!(..,
//! git_files)`) prints, run in the directory. Directories with none of
//! them aren't there. xtask knows nothing of what the command is: it runs
//! it, as it runs a kernel's build scripts.
//!
//! Both kinds go one way: a listing of paths (the command's, or a walk of
//! the directory by several threads), then the files hashed in parallel
//! and put into the tree. On a change, what is at each path that changed
//! is listed again and replaces what was there. Everything is, after
//! dropped events or when a changed path matches one of the lister's
//! patterns.
//!
//! `xtask run` begins the scan before it builds the kernel, for the
//! directories its last build declared ([`begin`]). It's taken if the new
//! build declares the same, else done again.
//!
//! A file's hash is kept by path, with its inode, size, mtime and ctime
//! (`target/purebin-cache/host-hashes`), and hashed again only if one of
//! those changed.
//!
//! Shortcuts: listings are never deleted. A change FSEvents reports late
//! (its latency, 10 ms) can be missed by a program that exits right after
//! it; its result stands until the root changes.

use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata};
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use std::{fs, mem, process, str, thread};

use sha2::{Digest, Sha256};

use crate::hex;

/// A host directory a kernel declares: where, its tag, and what lists
/// its files if it has only some.
#[derive(Clone, PartialEq)]
pub(crate) struct Dir {
    pub path: PathBuf,
    pub tag: String,
    pub lister: Option<Lister>,
}

/// The command a kernel names to list a directory's files.
#[derive(Clone, PartialEq)]
pub(crate) struct Lister {
    /// The command and its arguments. Run in the directory, it prints the
    /// files' relative paths, each ended by NUL. To list only some paths,
    /// they're appended, each after `path_prefix`.
    pub argv: Vec<String>,
    pub path_prefix: Vec<u8>,
    /// A change at a path one of these matches lists everything again.
    /// `*` is any bytes within a name, `**/` any directories, a final
    /// `/**` anything under.
    pub relist: Vec<Vec<u8>>,
}

/// The directories being watched. Stops watching and saves the hashes on
/// drop.
pub(crate) struct Watched {
    /// Each directory's watcher, and the thread applying its events, which
    /// ends once the watcher is dropped.
    watchers: Vec<(notify::RecommendedWatcher, JoinHandle<()>)>,
    hashes: Arc<Mutex<Hashes>>,
    shares: Vec<Arc<Share>>,
    listings: Arc<Listings>,
}

/// Every directory's listing hashed during the boot, by its hash.
type Listings = Mutex<HashMap<[u8; 32], Arc<[u8]>>>;

/// A scan begun before the kernel was built ([`begin`]), of the
/// directories it was for.
type Early = (Vec<Dir>, JoinHandle<Result<Watched, String>>);

static EARLY: Mutex<Option<Early>> = Mutex::new(None);

/// Begins hashing and watching `shares`, those the kernel's last build
/// declared, in the background while it's built again. [`start`] takes the
/// result if the kernel declares the same.
pub(crate) fn begin(shares: Vec<Dir>, cache_dir: &Path) {
    let (s, cache_dir) = (shares.clone(), cache_dir.to_path_buf());
    let thread = thread::spawn(move || scan_all(&s, &cache_dir));
    *EARLY.lock().unwrap() = Some((shares, thread));
}

/// Hashes the shared directories, writes their listings into
/// `cache_dir`'s `host-trees`, and watches them. Listens on a socket in
/// `tmp` for the kernel's end ([`serve`]); returns it.
pub(crate) fn start(
    shares: &[Dir],
    cache_dir: &Path,
    tmp: &Path,
) -> Result<(Watched, PathBuf), String> {
    let early = EARLY.lock().unwrap().take();
    let watched = match early {
        Some((s, thread)) if s == shares => thread
            .join()
            .map_err(|_| "host directories: the scan panicked".to_string())?,
        // An early scan of other directories, or none: stopped, and done
        // now.
        other => {
            drop(other.map(|(_, thread)| thread.join()));
            scan_all(shares, cache_dir)
        }
    }?;
    fs::create_dir_all(tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let socket = tmp.join("host.sock");
    let _ = fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).map_err(|e| format!("{}: {e}", socket.display()))?;
    let (all, listings) = (watched.shares.clone(), watched.listings.clone());
    thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept()
            && let Err(e) = serve(stream, &all, &listings)
        {
            eprintln!("[xtask] host directories: {e}");
        }
    });
    Ok((watched, socket))
}

/// Watches and hashes the shared directories, their listings written.
fn scan_all(shares: &[Dir], cache_dir: &Path) -> Result<Watched, String> {
    let listings: Arc<Listings> = Arc::default();
    let hashes = Arc::new(Mutex::new(Hashes::load(cache_dir.join("host-hashes"))));
    let mut watched = Watched {
        watchers: Vec::new(),
        hashes: hashes.clone(),
        shares: Vec::new(),
        listings: listings.clone(),
    };
    let kernel = Arc::new(Mutex::new(None));
    for d in shares {
        let dir = &d.path;
        let share = Arc::new(Share {
            dir: dir.clone(),
            lister: d.lister.clone(),
            tag: d.tag.clone(),
            root: Mutex::new([0; 32]),
            kernel: kernel.clone(),
            listings: listings.clone(),
            tree: Mutex::new(Node::empty()),
            hashes: hashes.clone(),
            published: AtomicUsize::new(0),
        });
        // Watching starts before the scan (its events wait for the lock):
        // nothing changed meanwhile is missed.
        let mut tree = share.tree.lock().unwrap();
        watched.watchers.push(watch(share.clone())?);
        let t = Instant::now();
        let (scanned, hashed) = scan(dir, d.lister.as_ref(), &hashes)?;
        *tree = scanned;
        let (files, bytes) = tree.count();
        share.publish(&mut tree);
        eprintln!(
            "[xtask] host directory {}: {files} files, {} MB ({} MB hashed) in {:.1} s",
            dir.display(),
            bytes >> 20,
            hashed >> 20,
            t.elapsed().as_secs_f64()
        );
        drop(tree);
        watched.shares.push(share);
    }
    hashes.lock().unwrap().save();
    Ok(watched)
}

impl Watched {
    /// Directory `tag`'s root as last published, as hex and a newline.
    #[cfg(test)]
    fn root(&self, tag: &str) -> String {
        let s = self
            .shares
            .iter()
            .find(|s| s.tag == tag)
            .expect("the directory");
        format!("{}\n", hex(&*s.root.lock().unwrap()))
    }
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
    tag: String,
    /// Its root's hash as last published; changed only while holding
    /// `kernel`, so the kernel gets each once, in order.
    root: Mutex<[u8; 32]>,
    /// The kernel's end ([`serve`]), shared by every directory, once it
    /// connected.
    kernel: Arc<Mutex<Option<UnixStream>>>,
    listings: Arc<Listings>,
    tree: Mutex<Node>,
    hashes: Arc<Mutex<Hashes>>,
    /// How many roots it published: the watcher's work, for tests.
    published: AtomicUsize,
}

impl Share {
    /// Keeps the listings of directories changed since the last time,
    /// then sends the root's hash to the kernel, once it's connected.
    fn publish(&self, tree: &mut Node) {
        let root = tree.hash(&self.listings);
        let mut kernel = self.kernel.lock().unwrap();
        *self.root.lock().unwrap() = root;
        self.published.fetch_add(1, Ordering::Relaxed);
        if let Some(k) = kernel.as_mut() {
            // A kernel that went away reads nothing more.
            let _ = k.write_all(&self.root_message(root));
        }
    }

    fn root_message(&self, root: [u8; 32]) -> Vec<u8> {
        let mut body = vec![self.tag.len() as u8];
        body.extend_from_slice(self.tag.as_bytes());
        body.extend_from_slice(&root);
        frame(ROOT, 0, &body)
    }

    /// Takes the watcher's events: lists again what is at the paths that
    /// changed and puts it into the tree, then publishes the root.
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
        // Each path once, none under another; with many at once, all.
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
                // With only listed files, no directory is there without
                // one.
                tree.put(p, None, self.lister.is_some());
            }
        }
        fill(&mut tree, &self.dir, found, &self.hashes);
        self.publish(&mut tree);
    }
}

// The kernel's end: frames as `purebin-host`'s `link` module describes
// them (its numbers, both ways).
const LIST: u8 = 1;
const GET: u8 = 2;
const LISTING: u8 = 1;
const BYTES: u8 = 2;
const ROOT: u8 = 3;
const NONE: u8 = 4;

/// A frame: its length after the length, its kind, its request's id, its
/// body.
fn frame(kind: u8, id: u32, body: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(9 + body.len());
    f.extend_from_slice(&((5 + body.len()) as u32).to_le_bytes());
    f.push(kind);
    f.extend_from_slice(&id.to_le_bytes());
    f.extend_from_slice(body);
    f
}

/// Answers the kernel on `stream` until it goes away: first every
/// directory's root, then each root as it's published, and the listings
/// and files it asks for. Files are read by several threads, each answer
/// sent when ready: one large or slow file doesn't hold up the others.
fn serve(stream: UnixStream, shares: &[Arc<Share>], listings: &Listings) -> Result<(), String> {
    let mut reader = stream.try_clone().map_err(|e| e.to_string())?;
    let kernel = match shares.first() {
        Some(s) => s.kernel.clone(),
        None => return Ok(()),
    };
    {
        let mut k = kernel.lock().unwrap();
        let mut w = stream;
        for s in shares {
            let root = *s.root.lock().unwrap();
            w.write_all(&s.root_message(root))
                .map_err(|e| e.to_string())?;
        }
        *k = Some(w);
    }
    // An answer goes out whole, between others.
    let send = |reply: Vec<u8>| match kernel.lock().unwrap().as_mut() {
        Some(w) => w.write_all(&reply).is_ok(),
        None => false,
    };
    let (gets, queue) = mpsc::channel::<(u32, Vec<u8>)>();
    let queue = Mutex::new(queue);
    thread::scope(|scope| {
        for _ in 0..threads() {
            scope.spawn(|| {
                loop {
                    let Ok((id, body)) = queue.lock().unwrap().recv() else {
                        return;
                    };
                    let sha: [u8; 32] = body[..32].try_into().unwrap();
                    let rest = &body[32..];
                    let n = *rest.first().unwrap_or(&0) as usize;
                    let (tag, path) = (
                        rest.get(1..1 + n).unwrap_or(&[]),
                        rest.get(1 + n..).unwrap_or(&[]),
                    );
                    let reply = match shares
                        .iter()
                        .find(|s| s.tag.as_bytes() == tag)
                        .and_then(|s| read_file(&s.dir, path, &sha))
                    {
                        Some(b) => frame(BYTES, id, &b),
                        None => frame(NONE, id, &[]),
                    };
                    if !send(reply) {
                        return;
                    }
                }
            });
        }
        let mut head = [0u8; 4];
        while reader.read_exact(&mut head).is_ok() {
            let mut body = vec![0u8; u32::from_le_bytes(head) as usize];
            reader.read_exact(&mut body).map_err(|e| e.to_string())?;
            if body.len() < 5 + 32 {
                return Err("a short request".to_string());
            }
            let (kind, id) = (body[0], u32::from_le_bytes(body[1..5].try_into().unwrap()));
            match kind {
                LIST => {
                    let hash: [u8; 32] = body[5..37].try_into().unwrap();
                    let listing = listings.lock().unwrap().get(&hash).cloned();
                    let reply = match listing {
                        Some(l) => frame(LISTING, id, &l),
                        None => frame(NONE, id, &[]),
                    };
                    if !send(reply) {
                        break;
                    }
                }
                GET => drop(gets.send((id, body.split_off(5)))),
                _ => return Err(format!("an unknown request ({kind})")),
            }
        }
        drop(gets); // the readers end
        Ok(())
    })?;
    *kernel.lock().unwrap() = None;
    Ok(())
}

/// The bytes of relative path `path` under `dir`, if their SHA-256 is
/// `sha`: a file changed since it was hashed isn't what the kernel asks
/// for.
fn read_file(dir: &Path, path: &[u8], sha: &[u8; 32]) -> Option<Vec<u8>> {
    let rel = Path::new(OsStr::from_bytes(path));
    if path.is_empty()
        || !rel
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    let bytes = fs::read(dir.join(rel)).ok()?;
    (digest(&[&bytes]) == *sha).then_some(bytes)
}

/// Whether relative path `p` is `at` or under it. An empty `at` is the
/// root.
fn under(p: &[u8], at: &[u8]) -> bool {
    at.is_empty() || p == at || (p.starts_with(at) && p[at.len()] == b'/')
}

/// What a listing found at a path relative to the directory, with its
/// metadata if the listing read it.
struct Found {
    path: Vec<u8>,
    meta: Option<Metadata>,
}

/// What is in `dir` at relative `paths`, the root being empty: what
/// `lister` prints there, else everything, directories too.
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

/// The paths `lister` prints in `dir`, all or at `paths`, sorted.
fn listed(dir: &Path, lister: &Lister, paths: Option<&[Vec<u8>]>) -> Result<Vec<Vec<u8>>, String> {
    let name = lister.argv.join(" ");
    let mut cmd = Command::new(&lister.argv[0]);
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

/// Everything at `paths` in `dir`, and under a directory, walked by
/// several threads.
fn walk(dir: &Path, paths: &[Vec<u8>]) -> Vec<Found> {
    let found = Mutex::new(Vec::new());
    // Directories to read, and how many are being read.
    let todo = Mutex::new((Vec::new(), 0usize));
    for p in paths {
        let Ok(m) = fs::symlink_metadata(dir.join(OsStr::from_bytes(p))) else {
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
    let more = Condvar::new();
    thread::scope(|s| {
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
                    for e in fs::read_dir(dir.join(OsStr::from_bytes(&d)))
                        .into_iter()
                        .flatten()
                        .filter_map(|e| e.ok())
                    {
                        let Ok(m) = fs::symlink_metadata(e.path()) else {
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

/// Puts what was `found` in `dir` into `tree`: files, hashed in parallel
/// unless their hash is kept, links, and directories (empty for a
/// submodule git lists). Returns the bytes hashed.
fn fill(tree: &mut Node, dir: &Path, mut found: Vec<Found>, hashes: &Mutex<Hashes>) -> u64 {
    // In path order, a directory before what's in it.
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found.dedup_by(|a, b| a.path == b.path);
    let hashed = AtomicU64::new(0);
    let next = AtomicUsize::new(0);
    let nodes: Vec<Mutex<Option<Node>>> = found.iter().map(|_| Mutex::new(None)).collect();
    thread::scope(|s| {
        for _ in 0..threads() {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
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

/// What is at `path`, `meta` its metadata if read: a file, hashed unless
/// its hash is kept, a link, or an empty directory.
fn node_at(
    path: &Path,
    meta: Option<&Metadata>,
    hashes: &Mutex<Hashes>,
    hashed: &AtomicU64,
) -> Option<Node> {
    let read;
    let m = match meta {
        Some(m) => m,
        None => {
            read = fs::symlink_metadata(path).ok()?;
            &read
        }
    };
    let ft = m.file_type();
    if ft.is_symlink() {
        return fs::read_link(path)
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
            hashed.fetch_add(stamp.size, Ordering::Relaxed);
            hashes.lock().unwrap().keep(path.to_path_buf(), stamp, sha);
            sha
        }
    };
    Some(Node::File { size: m.len(), sha })
}

/// The tree of `dir`, with only the files `lister` prints if any, and the
/// bytes hashed.
fn scan(
    dir: &Path,
    lister: Option<&Lister>,
    hashes: &Mutex<Hashes>,
) -> Result<(Node, u64), String> {
    let mut tree = Node::empty();
    let hashed = fill(&mut tree, dir, list(dir, lister, &[Vec::new()])?, hashes);
    Ok((tree, hashed))
}

/// Threads for a scan. Not every CPU: more stat no faster and slow the
/// kernel's build, which runs meanwhile (`begin`).
fn threads() -> usize {
    thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(8)
}

enum Node {
    File {
        size: u64,
        sha: [u8; 32],
    },
    Link(Vec<u8>),
    /// Its entries, and its hash once computed, cleared when one changes.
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

    /// Puts `node` at relative, `/`-separated `path`, or with `None`
    /// removes what is there. Directories are made on the way, and their
    /// hashes cleared. With `prune`, directories a removal leaves empty go
    /// too.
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

    /// Its hash. A directory's listing is kept in `listings` when its
    /// hash is computed.
    fn hash(&mut self, listings: &Listings) -> [u8; 32] {
        match self {
            Node::File { sha, .. } => digest(&[b"f\0", sha]),
            Node::Link(target) => digest(&[b"l\0", target]),
            Node::Dir { entries, hash } => {
                if let Some(h) = hash {
                    return *h;
                }
                let mut h = Sha256::new();
                h.update(b"d\0");
                let mut listing = Vec::new();
                for (name, e) in entries.iter_mut() {
                    let eh = e.hash(listings);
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
                listings
                    .lock()
                    .unwrap()
                    .entry(hash_now)
                    .or_insert_with(|| listing.into());
                *hash = Some(hash_now);
                hash_now
            }
        }
    }
}

/// What says a file is unchanged since it was hashed.
#[derive(Clone, Copy, Debug, PartialEq)]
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

/// A file's bytes' SHA-256, with its stamp, which is the same before and
/// after reading it: the file didn't change meanwhile.
fn hash_file(path: &Path) -> Option<(Stamp, [u8; 32])> {
    for _ in 0..3 {
        let before = Stamp::of(&fs::symlink_metadata(path).ok()?);
        let mut f = File::open(path).ok()?;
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

/// Files' hashes by path, with their stamps. The file `host-hashes` has a
/// line per file: `ino size mtime mtime_ns ctime ctime_ns sha256 path`; a
/// later line for a path replaces an earlier one. A save appends the
/// files hashed since the last (a boot's are few, the file large: a
/// rewrite of it took ~160 ms), and rewrites it only once most lines are
/// replaced ones.
struct Hashes {
    file: PathBuf,
    map: HashMap<PathBuf, (Stamp, [u8; 32])>,
    /// Paths hashed since the last load or save.
    new: Vec<PathBuf>,
    /// Lines in the file as last loaded or saved.
    lines: usize,
}

impl Hashes {
    fn new(file: PathBuf) -> Hashes {
        Hashes {
            file,
            map: HashMap::new(),
            new: Vec::new(),
            lines: 0,
        }
    }

    fn load(file: PathBuf) -> Hashes {
        let mut h = Hashes::new(file);
        let text = fs::read(&h.file).unwrap_or_default();
        for line in text.split(|&b| b == b'\n') {
            let mut f = line.splitn(8, |&b| b == b' ');
            let mut num = || str::from_utf8(f.next()?).ok()?.parse::<i64>().ok();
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
            h.lines += 1;
            h.map.insert(
                PathBuf::from(OsString::from_vec(path.to_vec())),
                (stamp, sha),
            );
        }
        h
    }

    /// Keeps `path`'s hash, to be saved.
    fn keep(&mut self, path: PathBuf, stamp: Stamp, sha: [u8; 32]) {
        self.map.insert(path.clone(), (stamp, sha));
        self.new.push(path);
    }

    /// Writes the hashes kept since the last save, if any.
    fn save(&mut self) {
        if self.new.is_empty() {
            return;
        }
        if let Some(dir) = self.file.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let mut out = Vec::new();
        let new = mem::take(&mut self.new);
        if self.lines + new.len() > 2 * self.map.len() {
            for (p, (s, sha)) in &self.map {
                line(p, s, sha, &mut out);
            }
            self.lines = self.map.len();
            let _ = write_new(&self.file, &out, true);
            return;
        }
        for p in &new {
            let (s, sha) = &self.map[p];
            line(p, s, sha, &mut out);
        }
        self.lines += new.len();
        // One write: appends of other xtasks don't interleave with it. One
        // landing on a file another just replaced is lost, a hash to do
        // again.
        let _ = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&self.file)
            .and_then(|mut f| f.write_all(&out));

        fn line(p: &Path, s: &Stamp, sha: &[u8; 32], out: &mut Vec<u8>) {
            let p = p.as_os_str().as_bytes();
            if p.contains(&b'\n') {
                return;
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
    }

    /// The kept hash of `path`, if it's unchanged.
    fn kept(&self, path: &Path, meta: &Metadata) -> Option<[u8; 32]> {
        self.map
            .get(path)
            .filter(|(s, _)| *s == Stamp::of(meta))
            .map(|(_, sha)| *sha)
    }
}

/// Writes `file` through a temporary file and a rename, so readers see the
/// old or the new contents. Unless `replace`, not if it exists.
fn write_new(file: &Path, data: &[u8], replace: bool) -> Result<(), String> {
    if !replace && file.exists() {
        return Ok(());
    }
    // A name of its own, since other threads and processes write the same
    // files.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let tmp = file.with_file_name(format!(
        ".{}.{}.{n}",
        file.file_name().unwrap().to_string_lossy(),
        process::id()
    ));
    fs::write(&tmp, data)
        .and_then(|()| fs::rename(&tmp, file))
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
    let s = str::from_utf8(s).ok()?;
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// Watches a share's directory with `notify`: FSEvents on macOS, events
/// per file, 10 ms of latency; inotify on Linux. A thread applies its
/// events in batches, what came meanwhile at once.
///
/// Only changes are events: every event is taken as one ([`Share::changed`]
/// lists its path again), so an event for a read, which notify's default
/// reports on Linux (an open), would make the listing's own reads events,
/// without end.
fn watch(share: Arc<Share>) -> Result<(notify::RecommendedWatcher, JoinHandle<()>), String> {
    use notify::Watcher;
    let (tx, rx) = mpsc::channel();
    let config = notify::Config::default()
        .with_fsevent_latency(Duration::from_millis(10))
        .with_event_kinds(notify::EventKindMask::CORE | notify::EventKindMask::ACCESS_CLOSE);
    let mut watcher = notify::RecommendedWatcher::new(tx, config)
        .map_err(|e| format!("watching {}: {e}", share.dir.display()))?;
    watcher
        .watch(&share.dir, notify::RecursiveMode::Recursive)
        .map_err(|e| format!("watching {}: {e}", share.dir.display()))?;
    let thread = thread::spawn(move || {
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
    use std::{env, fs};

    use super::*;

    /// Saved hashes load back, a later one for a path replacing the
    /// earlier, and the file is rewritten once most lines are replaced.
    #[test]
    fn hashes_save_and_load() {
        let file = env::temp_dir().join(format!("purebin-host-hashes-{}", process::id()));
        let _ = fs::remove_file(&file);
        let stamp = |size| Stamp {
            ino: 1,
            size,
            mtime: (2, 3),
            ctime: (4, 5),
        };
        let mut h = Hashes::load(file.clone());
        h.keep("/a".into(), stamp(1), [1; 32]);
        h.keep("/b".into(), stamp(2), [2; 32]);
        h.save();
        let mut h = Hashes::load(file.clone());
        assert_eq!(h.lines, 2);
        h.save();
        h.keep("/a".into(), stamp(3), [3; 32]);
        h.save();
        let mut h = Hashes::load(file.clone());
        assert_eq!(h.lines, 3);
        assert_eq!(h.map[Path::new("/a")], (stamp(3), [3; 32]));
        assert_eq!(h.map[Path::new("/b")], (stamp(2), [2; 32]));
        h.keep("/a".into(), stamp(4), [4; 32]);
        h.keep("/b".into(), stamp(5), [5; 32]);
        h.save();
        let h = Hashes::load(file.clone());
        assert_eq!(h.lines, 2);
        assert_eq!(h.map[Path::new("/a")], (stamp(4), [4; 32]));
        assert_eq!(h.map[Path::new("/b")], (stamp(5), [5; 32]));
        fs::remove_file(&file).unwrap();
    }

    /// After each edit, FSEvents brings the root to what a scan of the
    /// directory gives.
    #[test]
    fn edits_reach_the_root() {
        let base = env::temp_dir().join(format!("purebin-host-tree-{}", process::id()));
        let dir = base.join("d");
        fs::create_dir_all(dir.join("sub/deep")).unwrap();
        fs::write(dir.join("a.txt"), "a").unwrap();
        fs::write(dir.join("sub/deep/b.txt"), "b").unwrap();
        let dir = dir.canonicalize().unwrap();
        let (watched, _) = start(
            &[Dir {
                path: dir.clone(),
                tag: "t".into(),
                lister: None,
            }],
            &base.join("cache"),
            &base.join("tmp"),
        )
        .unwrap();
        let listings = watched.listings.clone();
        let scanned = || {
            let h = Mutex::new(Hashes::new(base.join("unused")));
            format!(
                "{}\n",
                hex(&scan(&dir, None, &h).unwrap().0.hash(&listings))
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
            let before = watched.root("t");
            edit();
            let want = scanned();
            assert_ne!(before, want, "{what}: the scan didn't change");
            let t = Instant::now();
            while watched.root("t") != want {
                assert!(
                    t.elapsed().as_secs() < 5,
                    "{what}: the root isn't the scan's"
                );
                thread::sleep(Duration::from_millis(10));
            }
        }
        drop(watched);
        fs::remove_dir_all(&base).unwrap();
    }

    /// Reading the directory's files publishes nothing: reads aren't
    /// changes.
    #[test]
    fn reads_publish_nothing() {
        let base = env::temp_dir().join(format!("purebin-host-tree-reads-{}", process::id()));
        let dir = base.join("d");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("a.txt"), "a").unwrap();
        fs::write(dir.join("sub/b.txt"), "b").unwrap();
        let dir = dir.canonicalize().unwrap();
        let (watched, _) = start(
            &[Dir {
                path: dir.clone(),
                tag: "t".into(),
                lister: None,
            }],
            &base.join("cache"),
            &base.join("tmp"),
        )
        .unwrap();
        let published = || watched.shares[0].published.load(Ordering::Relaxed);
        thread::sleep(Duration::from_millis(200));
        let before = published();
        for _ in 0..3 {
            fs::read(dir.join("a.txt")).unwrap();
            fs::read(dir.join("sub/b.txt")).unwrap();
            fs::read_dir(dir.join("sub")).unwrap().for_each(drop);
            thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(published(), before, "reads published roots");
        drop(watched);
        fs::remove_dir_all(&base).unwrap();
    }

    /// With only git's files, after each edit, the root is what git's
    /// listing of the directory gives. A file added in an ignored directory
    /// changes nothing.
    #[test]
    fn git_files_follow_git() {
        let base = env::temp_dir().join(format!("purebin-host-tree-git-{}", process::id()));
        let dir = base.join("d");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::create_dir_all(dir.join("ignored")).unwrap();
        fs::write(dir.join(".gitignore"), "ignored/\n").unwrap();
        fs::write(dir.join("a.txt"), "a").unwrap();
        fs::write(dir.join("sub/b.txt"), "b").unwrap();
        fs::write(dir.join("ignored/i.txt"), "i").unwrap();
        let dir = dir.canonicalize().unwrap();
        let git = |args: &[&str]| {
            let ok = Command::new("git")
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
        let (watched, _) = start(
            &[Dir {
                path: dir.clone(),
                tag: "t".into(),
                lister: Some(lister.clone()),
            }],
            &base.join("cache"),
            &base.join("tmp"),
        )
        .unwrap();
        let listings = watched.listings.clone();
        let listed = || {
            let h = Mutex::new(Hashes::new(base.join("unused")));
            format!(
                "{}\n",
                hex(&scan(&dir, Some(&lister), &h).unwrap().0.hash(&listings))
            )
        };
        let root = || watched.root("t");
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
                thread::sleep(Duration::from_millis(10));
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
