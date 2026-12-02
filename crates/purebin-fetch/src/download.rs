//! Downloads: files from the internet, each pinned by its hash, fetched by
//! a restricted program (curl), checked by the kernel, cached.
//!
//! ```ignore
//! let downloads = purebin_fetch::download::Downloads::new(k, cache, net);
//! downloads.allow(purebin_net::outbound!("example.org", 443));        // where curl may connect
//! let f = downloads.file(URL, Hash::sha256_hex(SHA256));              // a pinned file
//! ```
//!
//! The unit is a pinned file, [`Downloads::file`]`(url, hash)`
//! ([`Hash::Sha256`], or [`Hash::Checked`], a file
//! the layer checks itself, e.g. by a signature): the layers built on it ask for
//! files and use them once they're [`done`](Fetch::done):
//! [`nix`](crate::nix) (store paths),
//! [`mirror`](crate::mirror) (a file per URL a client asks for).
//!
//! A file is looked up in the cache ([`purebin_host::cache`])
//! when it's asked for: a SHA-256 file is the blob of that name; another
//! hash has a record `downloads/<key>` naming its blob. What isn't there
//! is fetched: every file missing at that point goes into one execution
//! of the fetcher (`download`, curl with `--parallel`, at most 15
//! connections per host, as npm), which starts once the kernel has
//! resolved the names of the allowed hosts. The fetcher is a tool with
//! one run, executed again whenever its list changes (what it fetches is
//! pinned, so it's computed from the list, like any run). Its files: `/in/list`, a curl config naming what to
//! download (`url = "..."`, `output = "/out/<n>"`) and where its hosts
//! are (`resolve = "host:port:ip"`: the kernel's answers, so curl needs no
//! DNS), `/out` for what it writes (its output), `/etc/hosts` with the
//! same addresses. Files asked for while it runs go into the next
//! execution. An execution the kernel aborts (out of RAM) is retried
//! after a backoff, as for any run.
//!
//! The fetcher is untrusted: what it writes is used only if it matches the
//! pinned hash; then it's stored in the cache. A file it didn't get, or got
//! wrong, is logged and [`Fetch::take`] gives `None`: the layer decides
//! (a store path's programs don't start; npm leaves the package out and
//! fails itself). Curl failing doesn't stop the kernel.
//!
//! The fetcher's permissions are its syscall table (here) and the hosts
//! the harness allows ([`Downloads::allow`]); it gets the host's clock
//! (certificate dates) and real randomness (TLS keys). Its binary is
//! nixpkgs' curl ([`CURL`], with the CA bundle [`CACERT`]) from the
//! downloads' own Nix store ([`Downloads::nix`]). It can't fetch itself:
//! its closure is read from the cache only, and xtask puts it there before
//! boot (a `.purebin_nix_prefetch` record names it; the kernel checks
//! every signature and hash). Without it, the downloads fail with a
//! message (run the kernel with xtask).

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin_machine::hash::sha256;
use purebin_machine::leak_str;
use purebin_machine::Kernel;
use purebin_posix::graph::Node;
use purebin_machine::hash::hex;
use purebin_host::cache::Cache;
use purebin_posix::fs::{Source, Tree};
use purebin_posix::run::{Run, Tool};
use purebin_net::{HostOutbound, Net, Sockets};

/// What a downloaded file must hash to.
#[derive(Clone, Copy)]
pub enum Hash {
    Sha256([u8; 32]),
    /// Not pinned: `check` says whether it's right (a signed Nix narinfo,
    /// [`purebin_fetch::nix`](crate::nix)). Cached under `key` (e.g. the
    /// SHA-256 of its URL), and checked again when read back.
    Checked { key: [u8; 32], check: fn(&[u8]) -> bool, what: &'static str },
}

impl Hash {
    /// A SHA-256 written as 64 hex digits; panics otherwise.
    pub fn sha256_hex(s: &str) -> Hash {
        let mut h = [0u8; 32];
        assert!(s.len() == 64, "download: a SHA-256 is 64 hex digits");
        for (i, b) in h.iter_mut().enumerate() {
            *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("download: a SHA-256 is hex");
        }
        Hash::Sha256(h)
    }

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

    /// The cache's record for a file with this hash (its name in
    /// `downloads`), if it needs one: a SHA-256 file is the blob itself.
    fn record(&self) -> Option<Vec<u8>> {
        match self {
            Hash::Sha256(_) => None,
            Hash::Checked { key, .. } => Some(hex(&sha256(format!("file\0checked\0{}", hex(key)).as_bytes())).into_bytes()),
        }
    }
}

/// A file asked for ([`Downloads::file`]).
pub struct Fetch {
    url: String,
    hash: Hash,
    state: RefCell<State>,
}

enum State {
    /// Not in the cache: waits for the fetcher's next run.
    Missing,
    /// In the fetcher's run, written to `/out/<n>`.
    Running(usize),
    Here(Vec<u8>),
    Taken,
    Failed,
}

impl Fetch {
    /// True once it's here, or couldn't be had.
    pub fn done(&self) -> bool {
        !matches!(*self.state.borrow(), State::Missing | State::Running(_))
    }

    /// The file's contents (checked), once [`done`](Self::done); `None` if
    /// it couldn't be had (logged), or was taken already.
    pub fn take(&self) -> Option<Vec<u8>> {
        let mut s = self.state.borrow_mut();
        if !matches!(*s, State::Here(_)) {
            return None;
        }
        match core::mem::replace(&mut *s, State::Taken) {
            State::Here(data) => Some(data),
            _ => unreachable!(),
        }
    }
}

/// The fetcher's arguments: everything in `/in/list`, in parallel.
const ARGV: &[&str] = &[
    "curl", "--fail", "--silent", "--show-error", "--location",
    // At most 15 connections to a host at once (as npm: maxsockets).
    "--parallel", "--parallel-max-host", "15",
    "--config", "/in/list",
];

/// A kernel's downloads (see the [module docs](self)).
pub struct Downloads {
    cache: &'static Cache,
    net: &'static Net,
    /// What the fetcher is to fetch (`/in/list`), set before each run.
    input: &'static Source,
    /// The fetcher (a tool) and its run (made once its store is known),
    /// executed again whenever the list changes; its output: `/out/<i>`.
    tool: &'static Tool,
    run: Cell<Option<&'static Run>>,
    /// Where it may connect, and its processes' sockets.
    outbound: &'static Outbound,
    /// Files missing from the cache, and those of the run going on.
    queue: RefCell<Vec<Rc<Fetch>>>,
    running: Cell<bool>,
    /// How many were missing when last asked: a run starts once that
    /// stays the same for a round (every layer has asked).
    seen: Cell<usize>,
    /// Its store: the fetcher and the store paths harnesses ask for.
    nix: Cell<Option<&'static crate::nix::Nix>>,
    /// The fetcher's closures (curl and its CA bundle from the store),
    /// loaded when a download first needs them.
    curl: Cell<Option<[&'static crate::nix::Closure; 2]>>,
}

/// The fetcher: nixpkgs' curl 8.23.0 for aarch64-linux (Hydra build
/// 352361178), and the CA bundle it uses (nixpkgs' cacert 3.131.1).
pub const CURL: &str = "/nix/store/ff0l1whvka07jcyc7sdgjlcp9q0nza10-curl-8.23.0-bin";
pub const CACERT: &str = "/nix/store/j21c6l74ch4fdzpl25lsywm0wy95s9gr-nss-cacert-3.131.1";

impl Downloads {
    /// Downloads with files in `cache`, fetched over `net` (by a program
    /// named `download`) with real randomness for TLS (a kernel that
    /// downloads gets the random-number device:
    /// [`host_entropy!`](purebin_posix::host_entropy)). Lives for the rest
    /// of the run.
    pub fn new(k: &mut Kernel, cache: &'static Cache, net: &'static Net) -> &'static Downloads {
        // The fetcher's store paths: xtask puts their closures into the
        // cache before boot (it can't fetch itself).
        let curl_paths = purebin_machine::record!(".purebin_nix_prefetch", [crate::nix::NixPrefetch; 2], [crate::nix::NixPrefetch::new(CURL), crate::nix::NixPrefetch::new(CACERT)]);
        let root = Tree::empty().dir("/out").file("/etc/passwd", b"root:x:0:0:root:/root:/bin/sh\n");
        let input = Source::new();
        let outbound: &'static Outbound = Box::leak(Box::default());
        let entropy = purebin_posix::random::Entropy::open(purebin_posix::host_entropy!());
        // Its binary: curl from its store (an input). What a run fetches is
        // pinned (the kernel checks it), so a run is computed from its
        // list: one the action cache has is answered from it.
        let tool = Tool::at(k, "download", leak_str(format!("{CURL}/bin/curl").as_bytes()), &["/", "/nix/store", "/in"], move |p, fds, files| {
            let sockets = Sockets::new(net, fds);
            outbound.add(sockets);
            let poll = purebin_posix::poll::Poll::new(fds);
            purebin_machine::syscalls!(p, {
                SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
                SET_ROBUST_LIST => purebin_posix::thread::set_robust_list,
                RSEQ            => purebin_posix::thread::rseq_unavailable,
                PRLIMIT64       => purebin_posix::process::prlimit64,
                IOCTL           => purebin_posix::console::ioctl_not_a_tty,
                RT_SIGACTION    => purebin_posix::signal::rt_sigaction_ignore,
                RT_SIGPROCMASK  => purebin_posix::signal::rt_sigprocmask_ignore,
                MMAP            => fds.mmap(), // the loader maps the libraries
                MUNMAP          => purebin_posix::mem::munmap,
                MREMAP          => purebin_posix::mem::mremap_copy,
                BRK             => purebin_posix::mem::brk,
                MPROTECT        => purebin_posix::ignore,
                MADVISE         => purebin_posix::mem::madvise,
                CLOCK_GETTIME   => purebin_posix::time::clock_gettime_host, // certificate dates
                GETTIMEOFDAY    => purebin_posix::time::gettimeofday_host,
                GETRANDOM       => entropy.getrandom(),           // TLS keys
                OPENAT          => files.openat(),
                NEWFSTATAT      => files.newfstatat(),
                FACCESSAT       => files.faccessat(),
                READLINKAT      => files.readlinkat(),
                CLOSE           => fds.close(),
                FCNTL           => fds.fcntl(),
                FSTAT           => fds.fstat(),
                LSEEK           => fds.lseek(),
                PREAD64         => fds.pread64(),
                READ            => fds.read(),
                WRITE           => fds.write(),
                WRITEV          => fds.writev(),
                SOCKET          => sockets.socket(),
                CONNECT         => sockets.connect(),
                SENDTO          => sockets.sendto(),
                RECVFROM        => sockets.recvfrom(),
                SETSOCKOPT      => sockets.setsockopt(),
                GETSOCKOPT      => sockets.getsockopt(), // SO_ERROR after a connect
                GETSOCKNAME     => sockets.getsockname(),
                GETPEERNAME     => sockets.getpeername(),
                // Waiting on its sockets, an eventfd to wake itself, who am I.
                PPOLL           => poll.ppoll(),
                PSELECT6        => poll.pselect6(),
                EVENTFD2        => poll.eventfd2(),
                EPOLL_CREATE1   => poll.epoll_create1(),
                EPOLL_CTL       => poll.epoll_ctl(),
                EPOLL_PWAIT     => poll.epoll_pwait(),
                CLONE           => purebin_posix::thread::clone, // threads only
                CLONE3          => purebin_posix::thread::clone3,
                FUTEX           => purebin_posix::thread::futex,
                EXIT            => purebin_posix::thread::exit_thread,
                GETTID          => purebin_posix::thread::gettid,
                GETPID          => purebin_posix::process::getpid,
                UNAME           => purebin_posix::process::uname,
                GETUID          => purebin_posix::process::getuid_root,
                GETEUID         => purebin_posix::process::getuid_root,
                GETGID          => purebin_posix::process::getuid_root,
                GETEGID         => purebin_posix::process::getuid_root,
                EXIT_GROUP      => purebin_posix::process::exit,
            });
        });
        // OpenSSL would probe the CPU by trying instructions and catching
        // SIGILL (no signals here): it's told what AT_HWCAP says instead.
        // And the CA bundle.
        let armcap = leak_str(format!("OPENSSL_armcap={:#x}", openssl_armcap(purebin_machine::arch::hwcaps().0)).as_bytes());
        tool.env(Box::leak(alloc::vec![armcap, leak_str(format!("SSL_CERT_FILE={CACERT}/etc/ssl/certs/ca-bundle.crt").as_bytes())].into_boxed_slice()));
        tool.keep(purebin_posix::fs::written_under(&["/out"]));
        let d: &'static Downloads = Box::leak(Box::new(Downloads {
            cache,
            net,
            input,
            tool,
            run: Cell::new(None),
            outbound,
            queue: RefCell::default(),
            running: Cell::new(false),
            seen: Cell::new(0),
            nix: Cell::new(None),
            curl: Cell::new(None),
        }));
        purebin_posix::graph::goal(d); // the scheduler starts its fetcher
        let nix = d.nix_store();
        let [curl_rec, cacert_rec] = curl_paths;
        let (curl, cacert) = (nix.closure_from_cache(curl_rec.path()), nix.closure_from_cache(cacert_rec.path()));
        d.curl.set(Some([curl, cacert]));
        // Its run: its root with /etc/hosts (the hosts it may reach,
        // resolved at boot), its binary and CA bundle, the list.
        let root = net.with_hosts(root);
        d.run.set(Some(d.tool.run(ARGV, &[root.into(), nix.store_of(&[curl, cacert]).into(), input.into()])));
        d
    }

    /// Its store of Nix store paths ([`purebin_fetch::nix`](crate::nix)),
    /// for harnesses to get programs from: the downloads may then reach
    /// `cache.nixos.org`. One per `Downloads`, shared by everything that
    /// uses it.
    pub fn nix(&'static self) -> &'static crate::nix::Nix {
        self.allow(purebin_net::outbound!("cache.nixos.org", 443));
        self.nix_store()
    }

    /// The store without reaching cache.nixos.org: what the fetcher's own
    /// store paths (curl, its CA bundle) come from, from the cache only.
    /// A kernel that never calls [`nix`](Self::nix) can't reach it.
    fn nix_store(&'static self) -> &'static crate::nix::Nix {
        if let Some(n) = self.nix.get() {
            return n;
        }
        let n = crate::nix::Nix::create(self);
        self.nix.set(Some(n));
        n
    }

    /// The file at `url` that hashes to `hash`, from the cache only: the
    /// fetcher's own store paths (it can't fetch them). Missing: it fails
    /// at once (logged).
    pub(crate) fn file_cached(&self, url: &str, hash: Hash) -> Rc<Fetch> {
        let state = match self.from_cache(&hash) {
            Some(data) => State::Here(data),
            None => {
                purebin_machine::klog!("download: {url} isn't in the cache: the fetcher's own files are put there by xtask before boot (run the kernel with cargo xtask)");
                State::Failed
            }
        };
        Rc::new(Fetch { url: url.into(), hash, state: RefCell::new(state) })
    }

    /// The cache its files go to (for layers that keep more there).
    pub(crate) fn cache(&self) -> &'static Cache {
        self.cache
    }

    /// The fetcher may connect to `dest` (and to nothing else outside).
    pub fn allow(&self, dest: &'static HostOutbound) -> &Self {
        self.outbound.allow(dest);
        self
    }

    /// The file at `url` that hashes to `hash`: from the cache if it's
    /// there, else fetched in the next run.
    pub fn file(&self, url: &str, hash: Hash) -> Rc<Fetch> {
        let state = match self.from_cache(&hash) {
            Some(data) => State::Here(data),
            None => State::Missing,
        };
        let missing = matches!(state, State::Missing);
        let f = Rc::new(Fetch { url: url.into(), hash, state: RefCell::new(state) });
        if missing {
            self.queue.borrow_mut().push(f.clone());
        }
        f
    }

    /// A file with `hash` from the cache, checked.
    fn from_cache(&self, hash: &Hash) -> Option<Vec<u8>> {
        // The blob's SHA-256 (its name) is checked when it's read.
        match (hash, hash.record()) {
            (Hash::Sha256(h), _) => self.cache.get_blob(b"blobs", hex(h).as_bytes()),
            (_, Some(record)) => self.cache.named_blob(&record).filter(|d| hash.matches(d)),
            (_, None) => None,
        }
    }

    /// Stores a fetched file (a failure only costs time next boot).
    fn store(&self, f: &Fetch, data: &[u8]) {
        let stored = match f.hash.record() {
            Some(record) => self.cache.put_named_blob(&record, data),
            None => self.cache.put_blob(b"blobs", data).map(drop),
        };
        if let Err(e) = stored {
            purebin_machine::klog!("download: storing {} in the cache failed: errno {}", f.url, e.0);
        }
    }

    fn missing(&self) -> usize {
        self.queue.borrow().iter().filter(|f| matches!(*f.state.borrow(), State::Missing)).count()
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
            let ips: Vec<String> = self.net.ips_of(host).iter().map(|&ip| format!("{}", core::net::Ipv4Addr::from(ip))).collect();
            if !ips.is_empty() {
                list += &format!("resolve = \"{host}:{port}:{}\"\n", ips.join(","));
            }
        }
        for (i, f) in queue.iter().enumerate() {
            list += &format!("url = {}\noutput = \"/out/{i}\"\n", quote(&f.url));
        }
        match &queue[..] {
            [f] => purebin_machine::klog!("download: fetching {}", f.url),
            q => purebin_machine::klog!("download: fetching {} files", q.len()),
        }
        drop(queue);
        // A new list: the run executes again (it reads it).
        self.input.set(Tree::empty().file_bytes("/list", purebin_machine::Bytes::copy_of(list.as_bytes()).expect("download: RAM for the list"), false));
        self.running.set(true);
        self.seen.set(0);
    }

    fn run(&self) -> &'static Run {
        self.run.get().expect("download: its run")
    }

    /// The run has its result: checks and stores what the fetcher wrote
    /// (whatever its status: what it got whole is kept, the rest fails).
    fn finish_run(&self, status: u32, ran: Tree) {
        self.running.set(false);
        if status != 0 {
            purebin_machine::klog!("download: the fetcher exited with {status}");
        }
        let (mut got, mut bytes, mut failed) = (0, 0, 0);
        let queue: Vec<Rc<Fetch>> = self.queue.borrow().clone();
        for f in queue {
            let State::Running(i) = *f.state.borrow() else { continue };
            // A copy: the fetcher's next run starts an empty layer.
            let data = ran.read(&format!("/out/{i}")).map(|d| d.as_slice().to_vec());
            let ok = match &data {
                Some(d) if f.hash.matches(d) => true,
                Some(d) => {
                    purebin_machine::klog!("download: {} ({} bytes) doesn't match its {}", f.url, d.len(), f.hash.name());
                    false
                }
                None => {
                    purebin_machine::klog!("download: the fetcher got nothing for {}", f.url);
                    false
                }
            };
            *f.state.borrow_mut() = match data {
                Some(d) if ok => {
                    self.store(&f, &d);
                    got += 1;
                    bytes += d.len();
                    State::Here(d)
                }
                _ => {
                    failed += 1;
                    State::Failed
                }
            };
        }
        self.queue.borrow_mut().retain(|f| matches!(*f.state.borrow(), State::Missing));
        purebin_machine::klog!("download: {got} files ({} KB), hashes match{}", bytes >> 10, if failed > 0 { format!("; {failed} couldn't be had") } else { String::new() });
    }
}

/// The downloads are a goal of the kernel's graph, ready while nothing
/// is missing: the scheduler runs the fetcher when files are (one run for
/// all of them, once every layer has asked).
impl Node for Downloads {
    fn ready(&self) -> bool {
        !self.running.get() && self.missing() == 0
    }

    /// Its run, while it fetches.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        if self.running.get() {
            each(self.run());
        }
    }

    /// A run ended: check and store what it fetched. Files missing (and
    /// asked for in a pass without new ones): start a run. Files wait for
    /// a run outside the kernel: for the names of the fetcher's hosts
    /// (DNS), for the fetcher's store paths, or for the round in which
    /// every layer has asked (the store's idle work asks for more).
    fn advance(&self) -> purebin_posix::graph::Step {
        use purebin_posix::graph::Step::{Moved, Waits, WaitsOutside};
        if self.running.get() {
            let Some((status, ran)) = self.run().outcome() else { return Waits };
            self.finish_run(status, ran);
            return Moved;
        }
        let missing = self.missing();
        if missing == 0 {
            return Waits;
        }
        if missing != self.seen.get() {
            self.seen.set(missing); // more may be asked for this round
            return WaitsOutside;
        }
        if !self.net.outbound_resolved() {
            return WaitsOutside;
        }
        // The fetcher itself comes from the store (the cache), loaded now
        // that a download needs it.
        let closures = self.curl.get().expect("download: the fetcher's closures");
        for c in closures {
            c.fetch();
        }
        if closures.iter().any(|c| c.failed()) {
            purebin_machine::klog!("download: the fetcher (curl) can't start: {missing} files couldn't be had");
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

/// Where the fetcher may connect ([`Downloads::allow`]), given to each of
/// its processes' sockets, also those made before.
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
    const MAP: [(u32, u32); 9] = [(1, 0), (3, 2), (5, 3), (6, 4), (4, 5), (21, 6), (18, 9), (19, 10), (17, 11)];
    MAP.iter().filter(|&&(hw, _)| hwcap >> hw & 1 == 1).fold(0, |caps, &(_, ssl)| caps | 1 << ssl)
}
