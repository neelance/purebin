//! npm's cache, made from a lockfile: every package `package-lock.json`
//! pins (by URL and SHA-512 integrity) is taken from the host cache or
//! downloaded by a restricted fetcher, checked, and laid out as npm's own
//! cache directory, so `npm install --offline` (or `npm ci --offline`)
//! installs without network access for npm.
//!
//! ```ignore
//! let packages = sys::npm::NpmCache::new(cache, app, "package-lock.json");
//! // The fetcher: curl with `--config /in/list`, files `packages.root()`,
//! // allowed to reach the registry only.
//! let fetcher = k.program(curl, &["curl", "--fail", "--location", "--config", "/in/list"]);
//! fetcher_sockets.allow_outbound(purebin::outbound!("registry.npmjs.org", 443));
//! packages.fetch_with(fetcher, net);
//! files.mount("/cache", packages.files());   // npm ... --cache /cache --offline
//! npm.start_after(packages);
//! ```
//!
//! The lockfile is read from a file system (the project's), at boot and
//! again whenever a waiting program is about to start: if it changed, the
//! program waits ([`StartSignal::ready`]) while the cache catches up.
//! Each package is looked up in the host cache (`downloads/<key>`, a
//! record naming a blob). The kernel writes the URLs of the missing ones
//! to the fetcher's `/in/list` in curl's config format (`url = "..."`,
//! `output = "/out/<n>"` per package) and starts it
//! once the names of its hosts are resolved. What the fetcher wrote is
//! used only if it matches the package's SHA-512. Then the packages go
//! into the host cache and into [`files`](NpmCache::files):
//! `_cacache/content-v2/sha512/..` holds each tarball as it is,
//! `_cacache/index-v5/..` one entry per URL (key, integrity, size, URL:
//! all npm needs offline). Waiting programs start.
//!
//! Packages for other platforms are left out, as npm does: the lockfile's
//! `os`, `cpu` and `libc` fields must allow Linux, arm64 and glibc.
//!
//! What a lockfile pins is all npm reads with `--offline`: no registry
//! metadata ("packuments") is needed while the lockfile is complete. A
//! package that can't be had (no SHA-512, a mismatch) is left out and
//! logged: npm then fails, saying it isn't cached.
//!
//! Shortcuts: packages must come from a registry over `https://` with a
//! `sha512-` integrity (git, `file:` and links are skipped: npm handles
//! links itself); the fetcher opens one connection per package; a fetcher
//! that fails stops the kernel.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use crate::hash::{sha1, sha256, sha512};
use crate::kernel::{Program, StartSignal, Subsystem};
use crate::sys::cache::{Cache, hex};
use crate::sys::download::{FetchState, Fetcher, Later, leak, leak_str};
use crate::sys::fs::{Access, FileSystem, Ram};
use crate::sys::net::Net;

/// A package pinned by the lockfile.
struct Package {
    url: String,
    /// The `sha512-<base64>` part of its integrity.
    integrity: String,
    sha512: [u8; 64],
    /// The tarball, once here.
    data: Cell<Option<&'static [u8]>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Lookup,
    Fetch,
    Done,
}

/// npm's cache for one lockfile (see the [module docs](self)).
pub struct NpmCache {
    cache: &'static Cache,
    /// Where the lockfile is.
    fs: &'static dyn FileSystem,
    path: &'static str,
    /// The lockfile the packages are from.
    lock: RefCell<Vec<u8>>,
    packages: RefCell<Vec<Package>>,
    fetcher: Fetcher,
    files: &'static Later,
    waiting: RefCell<Vec<&'static Program>>,
    phase: Cell<Phase>,
}

impl NpmCache {
    /// The packages the lockfile at `path` in `fs` pins (a
    /// `package-lock.json`, version 2 or 3; `path` relative to `fs`'s
    /// root). Lives for the rest of the run.
    pub fn new(cache: &'static Cache, fs: &'static dyn FileSystem, path: &'static str) -> &'static NpmCache {
        let npm: &'static NpmCache = Box::leak(Box::new(NpmCache {
            cache,
            fs,
            path,
            lock: RefCell::default(),
            packages: RefCell::default(),
            fetcher: Fetcher::new(),
            files: Later::new(),
            waiting: RefCell::default(),
            phase: Cell::new(Phase::Lookup),
        }));
        crate::kernel::register_subsystem(npm);
        npm
    }

    /// The fetcher's file system: mount it as its root (`/in/list`,
    /// `/out`, `/etc/hosts`).
    pub fn root(&self) -> &'static dyn FileSystem {
        self.fetcher.root
    }

    /// `fetcher` downloads the packages the cache doesn't have: run as
    /// curl with `--config /in/list` (see the [module docs](self)), on `net`.
    pub fn fetch_with(&'static self, fetcher: &'static Program, net: &'static Net) -> &'static NpmCache {
        self.fetcher.set(fetcher, net);
        self
    }

    /// True while it catches up with the lockfile (looking up or fetching
    /// packages): programs waiting for it haven't started yet.
    pub fn catching_up(&self) -> bool {
        self.phase.get() != Phase::Done
    }

    /// npm's cache directory (`--cache`), read-only; empty until the
    /// packages are here.
    pub fn files(&self) -> &'static dyn FileSystem {
        self.files
    }

    /// The lockfile as it is now (empty if it can't be read).
    fn read_lockfile(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let Ok(file) = self.fs.lookup(self.path.as_bytes()).and_then(|n| self.fs.open(n, Access::READ)) else { return out };
        let mut buf = alloc::vec![0u8; 64 << 10];
        while let Ok(n @ 1..) = file.read(&mut buf, out.len()) {
            out.extend_from_slice(&buf[..n]);
        }
        out
    }

    /// The packages `lockfile` pins; problems are logged, and what can't
    /// be had is left out.
    fn parse(&self, lockfile: &[u8]) -> Vec<Package> {
        let mut packages: Vec<Package> = Vec::new();
        let lock = json::parse(lockfile);
        let Some(pkgs) = lock.as_ref().and_then(|l| l.get("packages")).and_then(|p| p.entries()) else {
            crate::klog!("npm: /{} isn't a lockfile with \"packages\" (lockfileVersion 2 or 3)", self.path);
            return packages;
        };
        let mut other_platforms = 0;
        for (path, p) in pkgs {
            if !for_this_platform(p) {
                other_platforms += 1;
                continue; // npm skips it too (an optional dependency for another OS or CPU)
            }
            let (Some(url), Some(integrity)) = (p.get("resolved").and_then(|v| v.str()), p.get("integrity").and_then(|v| v.str())) else {
                continue; // the project itself, links, bundled packages
            };
            if !url.starts_with("https://") || packages.iter().any(|q| q.url == url) {
                continue; // git, file: (npm resolves these itself); the same tarball again
            }
            let sri = integrity.split_ascii_whitespace().find(|h| h.starts_with("sha512-"));
            let digest = sri.and_then(|h| base64(&h["sha512-".len()..])).filter(|d| d.len() == 64);
            let (Some(sri), Some(digest)) = (sri, digest) else {
                crate::klog!("npm: {path} has no usable sha512 integrity ({integrity}): left out");
                continue;
            };
            packages.push(Package { url: url.into(), integrity: sri.into(), sha512: digest.try_into().unwrap(), data: Cell::new(None) });
        }
        if other_platforms > 0 {
            crate::klog!("npm: {other_platforms} packages for other platforms left out");
        }
        packages
    }

    /// The cache's record for a package (its name in `downloads`).
    fn key(p: &Package) -> Vec<u8> {
        hex(&sha256(format!("npm\0{}", p.integrity).as_bytes())).into_bytes()
    }

    /// `data` if it is `p`'s tarball.
    fn check(p: &Package, data: &[u8]) -> bool {
        sha512(data) == p.sha512
    }

    /// Reads the lockfile and takes what is here already (from the last
    /// lockfile, or the host cache); true if every package is here.
    fn lookup(&self) -> bool {
        let lock = self.read_lockfile();
        let packages = self.parse(&lock);
        for p in &packages {
            let known = self.packages.borrow().iter().find(|q| q.integrity == p.integrity).and_then(|q| q.data.get());
            if known.is_some() {
                p.data.set(known);
                continue;
            }
            let blob = self.cache.client.borrow_mut().read_file(&[b"downloads/", &Self::key(p)[..]].concat()).ok();
            let data = blob.as_deref().and_then(|r| r.strip_prefix(b"blob ")).and_then(|b| self.cache.get_blob(b"blobs", b.trim_ascii()));
            if let Some(d) = data.filter(|d| Self::check(p, d)) {
                p.data.set(Some(leak(d)));
            }
        }
        *self.lock.borrow_mut() = lock;
        *self.packages.borrow_mut() = packages;
        self.packages.borrow().iter().all(|p| p.data.get().is_some())
    }

    /// The fetcher's next run: the missing packages, each to `/out/<n>`.
    fn want_missing(&self) {
        for (i, p) in self.packages.borrow().iter().enumerate().filter(|(_, p)| p.data.get().is_none()) {
            self.fetcher.want(&p.url, format!("/out/{i}"));
        }
    }

    /// Checks and stores what the fetcher wrote.
    fn take_fetched(&self) {
        let root = self.fetcher.root;
        let mut bytes = 0;
        for (i, p) in self.packages.borrow().iter().enumerate().filter(|(_, p)| p.data.get().is_none()) {
            let path = format!("out/{i}");
            // A copy: unlinking frees the file's own bytes.
            let data = root.lookup(path.as_bytes()).ok().and_then(|n| root.contents(n)).map(|d| leak(d.to_vec()));
            let _ = root.unlink(path.as_bytes());
            let Some(data) = data.filter(|d| Self::check(p, d)) else {
                match data {
                    Some(d) => crate::klog!("npm: {} ({} bytes) doesn't match its integrity {}: left out", p.url, d.len(), p.integrity),
                    None => crate::klog!("npm: the fetcher wrote nothing for {}: left out", p.url),
                }
                continue;
            };
            let stored = self.cache.put_blob(b"blobs", data).and_then(|blob| self.cache.put(b"downloads", &Self::key(p), format!("blob {}\n", hex(&blob)).as_bytes()));
            if let Err(e) = stored {
                crate::klog!("npm: storing {} in the cache failed: errno {}", p.url, e.0);
            }
            bytes += data.len();
            p.data.set(Some(data));
        }
        crate::klog!("npm: fetched {} KB, integrity matches", bytes >> 10);
    }

    /// Lays out npm's cache directory and starts the waiting programs.
    fn finish(&self) {
        let ram = Ram::new();
        let packages = self.packages.borrow();
        for p in packages.iter() {
            let Some(data) = p.data.get() else { continue };
            let key = format!("make-fetch-happen:request-cache:{}", p.url);
            let entry = format!(
                "{{\"key\":{},\"integrity\":{},\"time\":0,\"size\":{},\"metadata\":{{\"url\":{}}}}}",
                json::quote(&key),
                json::quote(&p.integrity),
                data.len(),
                json::quote(&p.url)
            );
            let line = format!("\n{}\t{entry}", hex(&sha1(entry.as_bytes())));
            ram.file(leak_str(format!("/_cacache/index-v5/{}", segments(&hex(&sha256(key.as_bytes())))).as_bytes()), leak(line.into_bytes()));
            ram.file(leak_str(format!("/_cacache/content-v2/sha512/{}", segments(&hex(&p.sha512))).as_bytes()), data);
        }
        crate::klog!("npm: {} packages in the cache", packages.len());
        drop(packages);
        self.files.fill(ram);
        self.phase.set(Phase::Done);
        let waiting: Vec<_> = self.waiting.borrow_mut().drain(..).collect();
        for p in waiting {
            p.start();
        }
    }
}

/// npm's platform check (npm-install-checks) for a lockfile entry: its
/// `os`, `cpu` and `libc` lists allow only the names listed, or exclude
/// the ones marked `!`. Programs here run on Linux on arm64, with glibc
/// (the Node build they get).
fn for_this_platform(p: &json::Value) -> bool {
    let allows = |field: &str, ours: &str| {
        let Some(list) = p.get(field).and_then(|v| v.items()) else { return true };
        let names: Vec<&str> = list.iter().filter_map(|v| v.str()).collect();
        if names.iter().any(|n| n.strip_prefix('!') == Some(ours)) {
            return false;
        }
        let allowed: Vec<&&str> = names.iter().filter(|n| !n.starts_with('!')).collect();
        allowed.is_empty() || allowed.iter().any(|n| **n == ours)
    };
    allows("os", "linux") && allows("cpu", "arm64") && allows("libc", "glibc")
}

/// cacache's directory layout for a hash: `ab/cd/ef...`.
fn segments(hex: &str) -> String {
    format!("{}/{}/{}", &hex[..2], &hex[2..4], &hex[4..])
}

/// Standard base64 (with padding, as in integrity strings).
fn base64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes().take_while(|&c| c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

impl StartSignal for NpmCache {
    fn add_waiting(&self, program: &'static Program) {
        self.waiting.borrow_mut().push(program);
    }

    /// Up to date with the lockfile as it is now; if it changed, catching
    /// up starts (in `idle`).
    fn ready(&self) -> bool {
        if self.phase.get() != Phase::Done {
            return false;
        }
        if self.read_lockfile() != *self.lock.borrow() {
            crate::klog!("npm: /{} changed", self.path);
            self.phase.set(Phase::Lookup);
            return false;
        }
        true
    }
}

impl Subsystem for NpmCache {
    fn keeps_alive(&self) -> bool {
        // The names of the fetcher's hosts come from the network (DNS).
        self.phase.get() == Phase::Fetch && self.fetcher.waits_for_net()
    }

    fn idle(&self) -> bool {
        match self.phase.get() {
            Phase::Lookup => {
                if self.lookup() {
                    self.finish();
                    return true;
                }
                assert!(self.fetcher.is_set(), "npm: packages aren't in the cache and there is no fetcher");
                self.want_missing();
                self.phase.set(Phase::Fetch);
                self.idle()
            }
            Phase::Fetch => match self.fetcher.poll("npm packages") {
                FetchState::Waiting => false,
                FetchState::Started => true,
                FetchState::Finished => {
                    self.take_fetched();
                    self.finish();
                    true
                }
            },
            Phase::Done => false,
        }
    }
}

/// Just enough JSON for a lockfile.
mod json {
    use alloc::string::String;
    use alloc::vec::Vec;

    pub enum Value {
        Null,
        Bool(#[allow(dead_code)] bool),
        Number,
        Str(String),
        Array(Vec<Value>),
        Object(Vec<(String, Value)>),
    }

    impl Value {
        pub fn get(&self, key: &str) -> Option<&Value> {
            self.entries()?.iter().find(|(k, _)| k == key).map(|(_, v)| v)
        }
        pub fn entries(&self) -> Option<&[(String, Value)]> {
            match self {
                Value::Object(e) => Some(e),
                _ => None,
            }
        }
        pub fn items(&self) -> Option<&[Value]> {
            match self {
                Value::Array(v) => Some(v),
                _ => None,
            }
        }
        pub fn str(&self) -> Option<&str> {
            match self {
                Value::Str(s) => Some(s),
                _ => None,
            }
        }
    }

    pub fn parse(text: &[u8]) -> Option<Value> {
        let mut p = Parser { s: text, at: 0 };
        let v = p.value(0)?;
        p.ws();
        (p.at == text.len()).then_some(v)
    }

    /// `s` as a JSON string.
    pub fn quote(s: &str) -> String {
        let mut out = String::from("\"");
        for c in s.chars() {
            match c {
                '"' => out += "\\\"",
                '\\' => out += "\\\\",
                c if (c as u32) < 0x20 => out += &alloc::format!("\\u{:04x}", c as u32),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    struct Parser<'a> {
        s: &'a [u8],
        at: usize,
    }

    impl Parser<'_> {
        fn ws(&mut self) {
            while self.s.get(self.at).is_some_and(|c| c.is_ascii_whitespace()) {
                self.at += 1;
            }
        }

        fn eat(&mut self, lit: &[u8]) -> bool {
            let yes = self.s[self.at..].starts_with(lit);
            if yes {
                self.at += lit.len();
            }
            yes
        }

        fn value(&mut self, depth: usize) -> Option<Value> {
            if depth > 64 {
                return None;
            }
            self.ws();
            match *self.s.get(self.at)? {
                b'{' => {
                    self.at += 1;
                    let mut entries = Vec::new();
                    self.ws();
                    if self.eat(b"}") {
                        return Some(Value::Object(entries));
                    }
                    loop {
                        self.ws();
                        let k = self.string()?;
                        self.ws();
                        if !self.eat(b":") {
                            return None;
                        }
                        entries.push((k, self.value(depth + 1)?));
                        self.ws();
                        if self.eat(b"}") {
                            return Some(Value::Object(entries));
                        }
                        if !self.eat(b",") {
                            return None;
                        }
                    }
                }
                b'[' => {
                    self.at += 1;
                    let mut items = Vec::new();
                    self.ws();
                    if self.eat(b"]") {
                        return Some(Value::Array(items));
                    }
                    loop {
                        items.push(self.value(depth + 1)?);
                        self.ws();
                        if self.eat(b"]") {
                            return Some(Value::Array(items));
                        }
                        if !self.eat(b",") {
                            return None;
                        }
                    }
                }
                b'"' => Some(Value::Str(self.string()?)),
                b't' => self.eat(b"true").then_some(Value::Bool(true)),
                b'f' => self.eat(b"false").then_some(Value::Bool(false)),
                b'n' => self.eat(b"null").then_some(Value::Null),
                b'-' | b'0'..=b'9' => {
                    while self.s.get(self.at).is_some_and(|c| matches!(c, b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')) {
                        self.at += 1;
                    }
                    Some(Value::Number)
                }
                _ => None,
            }
        }

        fn string(&mut self) -> Option<String> {
            if !self.eat(b"\"") {
                return None;
            }
            let mut out = String::new();
            loop {
                let c = *self.s.get(self.at)?;
                self.at += 1;
                match c {
                    b'"' => return Some(out),
                    b'\\' => {
                        let e = *self.s.get(self.at)?;
                        self.at += 1;
                        out.push(match e {
                            b'"' => '"',
                            b'\\' => '\\',
                            b'/' => '/',
                            b'b' => '\u{8}',
                            b'f' => '\u{c}',
                            b'n' => '\n',
                            b'r' => '\r',
                            b't' => '\t',
                            b'u' => {
                                let mut c = self.hex4()?;
                                if (0xD800..0xDC00).contains(&c) && self.eat(b"\\u") {
                                    let lo = self.hex4()?;
                                    c = 0x10000 + ((c - 0xD800) << 10) + (lo.checked_sub(0xDC00)? & 0x3FF);
                                }
                                char::from_u32(c).unwrap_or('\u{FFFD}')
                            }
                            _ => return None,
                        });
                    }
                    _ => {
                        // Copy a run of plain bytes (UTF-8) at once.
                        let start = self.at - 1;
                        while self.s.get(self.at).is_some_and(|&c| c != b'"' && c != b'\\') {
                            self.at += 1;
                        }
                        out += core::str::from_utf8(&self.s[start..self.at]).ok()?;
                    }
                }
            }
        }

        fn hex4(&mut self) -> Option<u32> {
            let h = core::str::from_utf8(self.s.get(self.at..self.at + 4)?).ok()?;
            self.at += 4;
            u32::from_str_radix(h, 16).ok()
        }
    }
}
