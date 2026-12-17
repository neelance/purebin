//! Downloads: files from the internet, each pinned by its hash, fetched by
//! a restricted program (curl), checked by the kernel, cached.
//!
//! ```ignore
//! let downloads = purebin_fetch::download::Downloads::new(k, cache, net);
//! downloads.allow(purebin_net::outbound!("example.org", 443));        // where curl may connect
//! let f = downloads.file(URL, Hash::Sha256(SHA256));                  // a pinned file ([u8; 32])
//! ```
//!
//! The unit is a pinned file, [`Downloads::file`]`(url, hash)`, pinned by
//! [`Hash::Sha256`] or [`Hash::Checked`] (a file the layer checks itself,
//! e.g. by a signature). The layers built on it ask for files and use them
//! once they're [`done`](Fetch::done): [`nix`](crate::nix) for store
//! paths, [`mirror`](crate::mirror) for a file per URL a client asks for.
//!
//! A file is looked up in the cache ([`purebin_cache`]) when it's asked
//! for: a record `ac/<key>`, its key from the file's hash, names its blob
//! and size. What isn't there is fetched. Every file missing at that point
//! goes into one execution of the fetcher (`download`: curl with
//! `--parallel`, at most 15 connections per host, as npm), which starts
//! once the kernel has resolved the names of the allowed hosts. Files
//! asked for while it runs go into the next execution.
//!
//! The fetcher is a tool with one run, executed again whenever its list
//! changes (what it fetches is pinned, so it's computed from the list,
//! like any run). It reads `/in/list`, a curl config naming what to
//! download (`url = "..."`, `output = "/<n>"`) and where its hosts are
//! (`resolve = "host:port:ip"`: the kernel's answers, so curl needs no
//! DNS), and `/etc/hosts` with the same addresses. Its output is what it
//! writes at its root. An execution the kernel aborts (out of RAM) is
//! retried after a backoff, as for any run.
//!
//! The fetcher is untrusted: what it writes is used, and stored in the
//! cache, only if it matches the pinned hash. A file it didn't get, or got
//! wrong, is logged, and [`Fetch::take`] gives `None`; the layer decides (a
//! store path's programs don't start; npm leaves the package out and
//! fails itself). Curl failing doesn't stop the kernel.
//!
//! The fetcher's permissions are its syscall table (here) and the hosts
//! the harness allows ([`Downloads::allow`]), with the clock (certificate
//! dates) and randomness (TLS keys) every program has. Its binary is
//! nixpkgs' curl ([`CURL`], with the CA bundle [`CACERT`]) from the
//! downloads' own Nix store ([`Downloads::nix`]). It can't fetch itself:
//! what of its closure the cache lacks, the cache's proxy fetches from
//! cache.nixos.org ([`Cache::fetched`]), and the kernel checks every
//! signature and hash and caches it, as for what the fetcher fetches.

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::mem;
use core::net::Ipv4Addr;
use core::task::Poll;

use purebin_cache::{Cache, Lookup};
use purebin_graph::{Node, Step};
use purebin_machine::hash::{hex, sha256};
use purebin_machine::{Bytes, Failure, Kernel, arch, leak_str};
use purebin_net::{HostOutbound, Net, Sockets};
use purebin_posix::fs::{Source, Tree, Var};
use purebin_posix::{fs, process, signal, thread};
use purebin_run::{Run, Tool, graph};

use crate::nix::{Closure, Nix};

/// What a downloaded file must hash to.
#[derive(Clone, Copy)]
pub enum Hash {
    Sha256([u8; 32]),
    /// Not pinned: `check` says whether it's right, as for a signed Nix
    /// narinfo ([`purebin_fetch::nix`](crate::nix)). Cached under `key`
    /// (e.g. the SHA-256 of its URL), and checked again when read back.
    Checked {
        key: [u8; 32],
        check: fn(&[u8]) -> bool,
        what: &'static str,
    },
}

impl Hash {
    fn matches(&self, data: &[u8]) -> bool {
        match self {
            Hash::Sha256(h) => sha256(data) == *h,
            Hash::Checked { check, .. } => check(data),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Hash::Sha256(_) => "SHA-256",
            Hash::Checked { what, .. } => what,
        }
    }

    /// The name in `ac` of the cache's record for a file with this hash.
    /// The record names the file's blob and size.
    fn record(&self) -> Vec<u8> {
        let what = match self {
            Hash::Sha256(h) => format!("file\0sha256\0{}", hex(h)),
            Hash::Checked { key, .. } => format!("file\0checked\0{}", hex(key)),
        };
        hex(&sha256(what.as_bytes())).into_bytes()
    }
}

/// A file asked for ([`Downloads::file`]).
pub struct Fetch {
    url: String,
    hash: Hash,
    /// The fetcher's own files: missing from the cache, fetched by the
    /// cache's proxy, never by the fetcher.
    cache_only: bool,
    cache: &'static Cache,
    cached: Cell<bool>,
    state: RefCell<State>,
}

enum State {
    /// Looked up in the cache.
    Looking(Rc<Lookup>),
    /// Not in the cache: waits for the fetcher's next run.
    Missing,
    /// In the fetcher's run, written to `/<n>`.
    Running(usize),
    /// Fetched by the cache's proxy (a `cache_only` file).
    Fetching(Rc<Lookup>),
    Here(Vec<u8>),
    Taken,
    Failed,
}

impl Fetch {
    /// True once it's here or couldn't be had.
    pub fn done(&self) -> bool {
        self.look();
        !matches!(
            *self.state.borrow(),
            State::Looking(_) | State::Missing | State::Running(_) | State::Fetching(_)
        )
    }

    /// While it's looked up in the cache, looks again once the lookup
    /// doesn't wait for the host. Its record names its blob (checked when
    /// read, and again against the pinned hash).
    fn look(&self) {
        let looking = match &*self.state.borrow() {
            State::Looking(l) if !l.asking() => Some(l.clone()),
            _ => None,
        };
        let Some(lookup) = looking else {
            return self.look_fetched();
        };
        let hash = self.hash;
        let Poll::Ready(found) = self
            .cache
            .named_blob(&lookup, &hash.record())
            .map(|d| d.filter(|d| hash.matches(d)))
        else {
            return;
        };
        self.cached.set(found.is_some());
        let state = match found {
            Some(data) => State::Here(data),
            None if self.cache_only => State::Fetching(self.cache.lookup()),
            None => State::Missing,
        };
        *self.state.borrow_mut() = state;
        self.look_fetched();
    }

    /// While the cache's proxy fetches it, looks again once the fetch
    /// doesn't wait for the host. What it fetched is checked, then cached.
    fn look_fetched(&self) {
        let l = match &*self.state.borrow() {
            State::Fetching(l) if !l.asking() => l.clone(),
            _ => return,
        };
        let Poll::Ready(got) = self.cache.fetched(&l, &self.url) else {
            return;
        };
        let state = match got {
            Some(data) if self.hash.matches(&data) => {
                self.cache.put_named_blob(&self.hash.record(), data.clone());
                State::Here(data)
            }
            Some(_) => {
                purebin_machine::klog!(
                    "download: {} from the cache's proxy doesn't match its {}",
                    self.url,
                    self.hash.name()
                );
                State::Failed
            }
            None => {
                purebin_machine::klog!("download: the cache's proxy couldn't fetch {}", self.url);
                State::Failed
            }
        };
        *self.state.borrow_mut() = state;
    }

    /// True if it came from the cache, not the fetcher. Known once
    /// [`done`](Self::done).
    pub fn from_cache(&self) -> bool {
        self.cached.get()
    }

    /// The file's checked contents, once [`done`](Self::done). `None` if it
    /// couldn't be had (logged) or was taken already.
    pub fn take(&self) -> Option<Vec<u8>> {
        let mut s = self.state.borrow_mut();
        if !matches!(*s, State::Here(_)) {
            return None;
        }
        match mem::replace(&mut *s, State::Taken) {
            State::Here(data) => Some(data),
            _ => unreachable!(),
        }
    }
}

/// The fetcher's arguments: everything in `/in/list`, in parallel.
const ARGV: &[&str] = &[
    "--fail",
    "--silent",
    "--show-error",
    "--location",
    // At most 15 connections to a host at once (as npm: maxsockets).
    "--parallel",
    "--parallel-max-host",
    "15",
    "--config",
    "/in/list",
];

/// A kernel's downloads.
pub struct Downloads {
    cache: &'static Cache,
    net: &'static Net,
    /// What the fetcher is to fetch (`/in/list`), set before each run.
    input: &'static Source,
    /// The fetcher's run, made once its store is known. Its output holds
    /// the files as `/<i>`.
    run: Cell<Option<&'static Run>>,
    /// Where it may connect, and its processes' sockets.
    outbound: &'static Outbound,
    /// Files missing from the cache, and those of the run going on.
    queue: RefCell<Vec<Rc<Fetch>>>,
    running: Cell<bool>,
    /// How many were missing when last asked. A run starts once that stays
    /// the same for a round, when every layer has asked.
    seen: Cell<usize>,
    /// Its store, with the fetcher and the store paths harnesses ask for.
    /// Set in `new`, since it needs the downloads.
    nix: Cell<Option<&'static Nix>>,
    /// The fetcher's closures (curl and its CA bundle from the store),
    /// loaded when a download first needs them.
    curl: Cell<Option<[&'static Closure; 2]>>,
}

/// The fetcher: nixpkgs' curl 8.23.0, and the CA bundle it uses (nixpkgs'
/// cacert 3.131.1), from Hydra evaluation 1832688 of `nixpkgs:unstable`.
pub const CURL: &str = crate::pin!(aarch64: "/nix/store/w9yianibmaidrxxfbnnagciv2md6nywr-curl-8.23.0-bin", x86_64: "/nix/store/bx3rs81wwi6r6q8ygvs9jwdd6q24j2vd-curl-8.23.0-bin");
pub const CACERT: &str = crate::pin!(aarch64: "/nix/store/7vkkfpyfh7h96xapfqsnk3m6g998q17c-nss-cacert-3.131.1", x86_64: "/nix/store/59xjwn1gim9ig7vq4fsad01rkmz31ry2-nss-cacert-3.131.1");

impl Downloads {
    /// Downloads with files in `cache`, fetched over `net` by a program
    /// named `download`. Lives for the rest of the run.
    pub fn new(k: &mut Kernel, cache: &'static Cache, net: &'static Net) -> &'static Downloads {
        // The fetcher can't fetch itself: what of its store paths' closures
        // the cache lacks, the cache's proxy fetches.
        cache.fetch_from(purebin_net::outbound!("cache.nixos.org", 443));
        let root = Tree::empty().file("/etc/passwd", b"root:x:0:0:root:/root:/bin/sh\n");
        let input = Source::new();
        let outbound: &'static Outbound = Box::leak(Box::default());
        // Its binary is curl from its store, an input. What a run fetches
        // is pinned and checked by the kernel, so a run is computed from
        // its list, and the action cache can answer it.
        let tool = Tool::new(
            k,
            leak_str(format!("{CURL}/bin/curl").as_bytes()),
            move |p, fds, files| {
                let sockets = Sockets::new(net, fds);
                outbound.add(sockets);
                fs::glibc(p, fds, files);
                crate::https(p, fds, sockets);
                purebin_machine::syscalls!(p, {
                    RT_SIGACTION    => signal::rt_sigaction_ignore,
                    RT_SIGPROCMASK  => signal::rt_sigprocmask_ignore,
                    MREMAP          => purebin_posix::mem::mremap_copy,
                    MADVISE         => purebin_posix::mem::madvise,
                    READLINKAT      => files.readlinkat(),
                    FCNTL           => fds.fcntl(),
                    PREAD64         => fds.pread64(),
                    // Threads, who am I.
                    FUTEX           => thread::futex,
                    EXIT            => thread::exit_thread,
                    GETTID          => thread::gettid,
                    GETPID          => process::getpid,
                    UNAME           => process::uname,
                    GETUID          => process::getuid_root,
                    GETEUID         => process::getuid_root,
                    GETGID          => process::getuid_root,
                    GETEGID         => process::getuid_root,
                });
            },
        );
        // OpenSSL would probe the CPU by trying instructions and catching
        // SIGILL, but there are no signals here: it's told what AT_HWCAP
        // says instead. Then the CA bundle.
        let armcap =
            leak_str(format!("OPENSSL_armcap={:#x}", openssl_armcap(arch::hwcaps().0)).as_bytes());
        // It serves every layer's files: on the dashboard, after what they
        // do.
        let tool = tool.shown_last().env(Box::leak(
            alloc::vec![
                armcap,
                leak_str(format!("SSL_CERT_FILE={CACERT}/etc/ssl/certs/ca-bundle.crt").as_bytes())
            ]
            .into_boxed_slice(),
        ));
        let d: &'static Downloads = Box::leak(Box::new(Downloads {
            cache,
            net,
            input,
            run: Cell::new(None),
            outbound,
            queue: RefCell::default(),
            running: Cell::new(false),
            seen: Cell::new(0),
            nix: Cell::new(None),
            curl: Cell::new(None),
        }));
        // A goal for good: the mirror and `file`'s callers ask for files
        // outside the graph, so no wait reaches it.
        graph::goal(d);
        let nix = Nix::create(d);
        d.nix.set(Some(nix));
        let (curl, cacert) = (nix.closure_from_cache(CURL), nix.closure_from_cache(CACERT));
        d.curl.set(Some([curl, cacert]));
        // Its mounts: its root with an /etc/hosts of the hosts it may
        // reach, resolved at boot; its binary and CA bundle; the list.
        let root = net.with_hosts(root);
        d.run.set(Some(
            tool.mount("/", root)
                .mount_read_only("/nix/store", nix.store_of(&[curl, cacert]))
                .mount("/in", input)
                .run(ARGV),
        ));
        d
    }

    /// Its store of Nix store paths ([`purebin_fetch::nix`](crate::nix)),
    /// for harnesses to get programs from. The downloads may then reach
    /// `cache.nixos.org`. One per `Downloads`, shared by everything that
    /// uses it.
    pub fn nix(&'static self) -> &'static Nix {
        self.allow(purebin_net::outbound!("cache.nixos.org", 443));
        self.nix.get().expect("download: its store")
    }

    /// The trust store's `etc/ssl/certs` ([`CACERT`]), to mount read-only
    /// at `/etc/ssl/certs`, where a program built elsewhere looks for it.
    /// From [`nix`](Self::nix).
    pub fn certs(&'static self) -> &'static dyn Var {
        self.nix().closure(CACERT).tree("etc/ssl/certs")
    }

    /// The file at `url` that hashes to `hash`, from the cache only (the
    /// fetcher's own store paths, which it can't fetch). Missing, it fails
    /// at once (logged).
    pub(crate) fn file_cached(&self, url: &str, hash: Hash) -> Rc<Fetch> {
        self.looked_up(url, hash, true)
    }

    /// The cache its files go to, for layers that keep more there.
    pub(crate) fn cache(&self) -> &'static Cache {
        self.cache
    }

    /// Lets the fetcher connect to `dest`. It connects to nothing else
    /// outside.
    pub fn allow(&self, dest: &'static HostOutbound) -> &Self {
        self.net.want_outbound(dest); // resolved before the fetcher's list is written
        self.outbound.allow(dest);
        self
    }

    /// The file at `url` that hashes to `hash`: from the cache if it's
    /// there, else fetched in the next run.
    pub fn file(&self, url: &str, hash: Hash) -> Rc<Fetch> {
        let f = self.looked_up(url, hash, false);
        self.queue.borrow_mut().push(f.clone());
        f
    }

    /// A file whose lookup in the cache starts now.
    fn looked_up(&self, url: &str, hash: Hash, cache_only: bool) -> Rc<Fetch> {
        let f = Rc::new(Fetch {
            url: url.into(),
            hash,
            cache_only,
            cache: self.cache,
            cached: Cell::new(false),
            state: RefCell::new(State::Looking(self.cache.lookup())),
        });
        f.look();
        f
    }

    /// Stores a fetched file. The cache writes it later; a failure only
    /// costs time next boot.
    fn store(&self, f: &Fetch, data: &[u8]) {
        self.cache.put_named_blob(&f.hash.record(), data.to_vec());
    }

    fn missing(&self) -> usize {
        self.queue
            .borrow()
            .iter()
            .filter(|f| matches!(*f.state.borrow(), State::Missing))
            .count()
    }

    /// Files still looked up in the cache, after looking again at those
    /// the host has answered.
    fn looking(&self) -> usize {
        let queue = self.queue.borrow().clone();
        queue
            .iter()
            .filter(|f| !f.done() && matches!(*f.state.borrow(), State::Looking(_)))
            .count()
    }

    /// Starts a run with every missing file someone still wants.
    fn start_run(&self) {
        let mut queue = self.queue.borrow_mut();
        queue.retain(|f| Rc::strong_count(f) > 1);
        if queue.is_empty() {
            return;
        }
        for (i, f) in queue.iter().enumerate() {
            *f.state.borrow_mut() = State::Running(i);
        }
        let mut hosts: Vec<(&str, u16)> = queue.iter().filter_map(|f| host_port(&f.url)).collect();
        hosts.sort();
        hosts.dedup();
        let mut list = String::new();
        for (host, port) in hosts {
            let ips: Vec<String> = self
                .net
                .ips_of(host)
                .iter()
                .map(|&ip| format!("{}", Ipv4Addr::from(ip)))
                .collect();
            if !ips.is_empty() {
                list += &format!("resolve = \"{host}:{port}:{}\"\n", ips.join(","));
            }
        }
        for (i, f) in queue.iter().enumerate() {
            list += &format!("url = {}\noutput = \"/{i}\"\n", quote(&f.url));
        }
        match &queue[..] {
            [f] => purebin_machine::klog!("download: fetching {}", f.url),
            q => purebin_machine::klog!("download: fetching {} files", q.len()),
        }
        drop(queue);
        // A new list, which the run reads, so it executes again.
        self.input.set(Tree::empty().file_bytes(
            "/list",
            Bytes::copy_of(list.as_bytes()).expect("download: RAM for the list"),
        ));
        self.running.set(true);
        self.seen.set(0);
    }

    fn run(&self) -> &'static Run {
        self.run.get().expect("download: its run")
    }

    /// Checks and stores what the fetcher wrote, once the run has its
    /// result. Whatever its status, what it got whole is kept, and the rest
    /// fails.
    fn finish_run(&self, status: Result<(), Failure>, ran: Tree) {
        self.running.set(false);
        if let Err(failure) = status {
            purebin_machine::klog!("download: the fetcher failed ({failure})");
        }
        let (mut got, mut bytes, mut failed) = (0, 0, 0);
        let queue: Vec<Rc<Fetch>> = self.queue.borrow().clone();
        for f in queue {
            let State::Running(i) = *f.state.borrow() else {
                continue;
            };
            // A copy, since the fetcher's next run starts an empty layer.
            let data = ran.read(&format!("/{i}")).map(|d| d.as_slice().to_vec());
            let state = match data {
                Some(d) if f.hash.matches(&d) => {
                    self.store(&f, &d);
                    got += 1;
                    bytes += d.len();
                    State::Here(d)
                }
                Some(d) => {
                    purebin_machine::klog!(
                        "download: {} ({} bytes) doesn't match its {}",
                        f.url,
                        d.len(),
                        f.hash.name()
                    );
                    State::Failed
                }
                None => {
                    purebin_machine::klog!("download: the fetcher got nothing for {}", f.url);
                    State::Failed
                }
            };
            failed += matches!(state, State::Failed) as usize;
            *f.state.borrow_mut() = state;
        }
        self.queue
            .borrow_mut()
            .retain(|f| matches!(*f.state.borrow(), State::Missing | State::Looking(_)));
        purebin_machine::klog!(
            "download: {got} files ({} KB), hashes match{}",
            bytes >> 10,
            if failed > 0 {
                format!("; {failed} couldn't be had")
            } else {
                String::new()
            }
        );
    }
}

/// The downloads are a goal of the kernel's graph, ready while nothing is
/// missing. When files are, the scheduler runs the fetcher: one run for
/// all of them, once every layer has asked.
impl Node for Downloads {
    fn ready(&self) -> bool {
        !self.running.get()
            && self.missing() == 0
            && !self
                .queue
                .borrow()
                .iter()
                .any(|f| matches!(*f.state.borrow(), State::Looking(_)))
    }

    /// Its run, while it fetches.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        if self.running.get() {
            each(self.run());
        }
    }

    /// When a run ended, checks and stores what it fetched. When files are
    /// missing and a step asked for no new ones, starts a run. Until then
    /// they wait outside the kernel, for DNS (the fetcher's hosts) or for
    /// the fetcher's store paths; or, when more were asked for since the
    /// last step, for a round in which every layer has asked (the store's
    /// idle work asks for more): that's a move ([`Step::MovedOn`]), so the
    /// kernel takes another round, and nothing is in flight to claim.
    fn advance(&self) -> Step {
        use purebin_graph::Step::{Moved, MovedOn, Waits, WaitsOutside};
        if self.running.get() {
            let (status, ran) = match self.run().whole_outcome() {
                Ok(outcome) => outcome,
                Err(step) => return step,
            };
            self.finish_run(status, ran);
            return Moved;
        }
        if self.looking() > 0 {
            return WaitsOutside; // the cache answers
        }
        // What the cache had isn't the fetcher's.
        let before = self.queue.borrow().len();
        self.queue
            .borrow_mut()
            .retain(|f| matches!(*f.state.borrow(), State::Missing));
        let missing = self.missing();
        if missing == 0 {
            return if before > 0 { Moved } else { Waits };
        }
        if missing != self.seen.get() {
            self.seen.set(missing); // more may be asked for this round
            return MovedOn;
        }
        if !self.net.outbound_resolved() {
            return WaitsOutside;
        }
        // The fetcher itself comes from the store, out of the cache, loaded
        // now that a download needs it.
        let closures = self.curl.get().expect("download: the fetcher's closures");
        for c in closures {
            c.fetch();
        }
        if closures.iter().any(|c| c.failed()) {
            purebin_machine::klog!(
                "download: the fetcher (curl) can't start: {missing} files couldn't be had"
            );
            for f in self.queue.borrow_mut().drain(..) {
                *f.state.borrow_mut() = State::Failed;
            }
            return Moved;
        }
        if !closures.iter().all(|c| c.ready()) {
            return WaitsOutside;
        }
        self.start_run();
        Moved
    }
}

/// Where the fetcher may connect ([`Downloads::allow`]). Given to each of
/// its processes' sockets, also to those made before.
#[derive(Default)]
struct Outbound {
    dests: RefCell<Vec<&'static HostOutbound>>,
    sockets: RefCell<Vec<&'static Sockets>>,
}

impl Outbound {
    fn allow(&self, dest: &'static HostOutbound) {
        self.dests.borrow_mut().push(dest);
        for s in self.sockets.borrow().iter() {
            s.allow_outbound(dest);
        }
    }

    fn add(&self, sockets: &'static Sockets) {
        for d in self.dests.borrow().iter() {
            sockets.allow_outbound(d);
        }
        self.sockets.borrow_mut().push(sockets);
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

/// OpenSSL's `OPENSSL_armcap` bits (`arm_arch.h`) for the features in
/// `hwcap` (`AT_HWCAP`): NEON, AES, SHA-1, SHA-256, PMULL, SHA-512, SM3,
/// SM4, SHA-3.
fn openssl_armcap(hwcap: u64) -> u64 {
    // (AT_HWCAP bit, OpenSSL bit)
    const MAP: [(u32, u32); 9] = [
        (1, 0),
        (3, 2),
        (5, 3),
        (6, 4),
        (4, 5),
        (21, 6),
        (18, 9),
        (19, 10),
        (17, 11),
    ];
    MAP.iter()
        .filter(|&&(hw, _)| hwcap >> hw & 1 == 1)
        .fold(0, |caps, &(_, ssl)| caps | 1 << ssl)
}
