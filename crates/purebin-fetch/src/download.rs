//! Downloads: files from the internet, each pinned by its hash, fetched by
//! a restricted program (curl), checked by the kernel, cached.
//!
//! ```ignore
//! let downloads = purebin_fetch::download::Downloads::new(k, cache, net, purebin_posix::host_entropy!());
//! downloads.allow(purebin_net::outbound!("nodejs.org", 443));          // where curl may connect
//! let node = downloads.archive(NODE_URL, NODE_SHA256);               // a .tar.gz, unpacked
//! ```
//!
//! The unit is a pinned file, [`Downloads::file`]`(url, hash)`
//! ([`Hash::Sha256`] or [`Hash::Sha512`]; or [`Hash::Checked`], a file
//! the layer checks itself, e.g. by a signature): the layers built on it ask for
//! files and use them once they're [`done`](Fetch::done):
//! [`archive`](Downloads::archive) (binaries and trees from a `.tar.gz`),
//! [`mirror`](crate::mirror) (a file per URL a client asks for).
//!
//! A file is looked up in the cache ([`purebin_host::cache`](purebin_host::cache))
//! when it's asked for: a SHA-256 file is the blob of that name; another
//! hash has a record `downloads/<key>` naming its blob. What isn't there
//! is fetched: every file missing at that point goes into one run of the
//! fetcher (`download`, curl with `--parallel`, at most 15 connections per
//! host, as npm), which starts once the kernel has resolved the names of
//! the allowed hosts. Its files: `/in/list`, a curl config naming what to
//! download (`url = "..."`, `output = "/out/<n>"`) and where its hosts
//! are (`resolve = "host:port:ip"`: the kernel's answers, so curl needs no
//! DNS), `/out` for what it writes, `/etc/hosts` with the same addresses.
//! Files asked for while it runs go into the next run.
//!
//! The fetcher is untrusted: what it writes is used only if it matches the
//! pinned hash; then it's stored in the cache. A file it didn't get, or got
//! wrong, is logged and [`Fetch::take`] gives `None`: the layer decides
//! (an archive's programs don't start; npm leaves the package out and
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

mod archive;

pub use archive::Archive;

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::hash::{sha256, sha512};
use purebin::{leak, leak_str};
use purebin::kernel::{Kernel, Program, StartSignal, Subsystem};
use purebin_host::cache::{Cache, hex};
use purebin_posix::fd::{OpenFile, Stat};
use purebin_posix::fs::{Access, FileSystem, Ram};
use purebin_net::{HostOutbound, Net, Sockets};
use purebin_posix::random::HostEntropy;
use purebin::syscall::{Ctx, Errno};

/// What a downloaded file must hash to.
#[derive(Clone, Copy)]
pub enum Hash {
    Sha256([u8; 32]),
    Sha512([u8; 64]),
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
            Hash::Sha512(h) => sha512(data) == *h,
            Hash::Checked { check, .. } => check(data),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Hash::Sha256(_) => "SHA-256",
            Hash::Sha512(_) => "SHA-512",
            Hash::Checked { what, .. } => what,
        }
    }

    /// The cache's record for a file with this hash (its name in
    /// `downloads`), if it needs one: a SHA-256 file is the blob itself.
    fn record(&self) -> Option<Vec<u8>> {
        match self {
            Hash::Sha256(_) => None,
            Hash::Sha512(h) => Some(hex(&sha256(format!("file\0sha512\0{}", hex(h)).as_bytes())).into_bytes()),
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
    pub fn url(&self) -> &str {
        &self.url
    }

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
    /// The fetcher's files.
    root: &'static Ram,
    files: &'static purebin_posix::fs::Files,
    fetcher: &'static Program,
    sockets: &'static Sockets,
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

/// Holds the fetcher until a run starts it.
struct Held;

impl StartSignal for Held {
    fn add_waiting(&self, _program: &'static Program) {}
}

impl Downloads {
    /// Downloads with files in `cache`, fetched over `net` (by a program
    /// named `download`) with real randomness for TLS (`entropy`:
    /// `purebin_posix::host_entropy!()`, written in the harness, so only kernels
    /// that download get the device). Lives for the rest of the run.
    pub fn new(k: &mut Kernel, cache: &'static Cache, net: &'static Net, entropy: &'static HostEntropy) -> &'static Downloads {
        // The fetcher's store paths: xtask puts their closures into the
        // cache before boot (it can't fetch itself).
        // A section of their own and no #[used]: the records are linked
        // exactly when this code is (linker.ld gathers the sections).
        #[unsafe(link_section = concat!(".purebin_nix_prefetch.", module_path!(), ".", line!(), ".", column!()))]
        static CURL_PATHS: [crate::nix::NixPrefetch; 2] = [crate::nix::NixPrefetch::new(CURL), crate::nix::NixPrefetch::new(CACERT)];
        ::core::hint::black_box(&CURL_PATHS);
        let root = Ram::new();
        root.dir("/out").dir("/etc").dir("/in");
        root.file("/etc/passwd", b"root:x:0:0:root:/root:/bin/sh\n");
        let p = k.program_later(ARGV);
        p.named("download");
        // OpenSSL would probe the CPU by trying instructions and catching
        // SIGILL (no signals here): it's told what AT_HWCAP says instead.
        // And the CA bundle.
        let armcap = leak_str(format!("OPENSSL_armcap={:#x}", openssl_armcap(purebin::arch::hwcaps().0)).as_bytes());
        p.env(Box::leak(alloc::vec![armcap, leak_str(format!("SSL_CERT_FILE={CACERT}/etc/ssl/certs/ca-bundle.crt").as_bytes())].into_boxed_slice()));
        let fds = purebin_posix::fd::Fds::new();
        let files = purebin_posix::fs::Files::new(fds, root);
        let sockets = Sockets::new(net, fds);
        let entropy = purebin_posix::random::Entropy::open(entropy);
        let poll = purebin_posix::poll::Poll::new(fds);
        use purebin_posix as sys;
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            SET_ROBUST_LIST => sys::thread::set_robust_list,
            RSEQ            => sys::thread::rseq_unavailable,
            PRLIMIT64       => sys::process::prlimit64,
            IOCTL           => sys::console::ioctl_not_a_tty,
            RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
            RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
            MMAP            => fds.mmap(), // the loader maps the libraries
            MUNMAP          => sys::mem::munmap,
            MREMAP          => sys::mem::mremap_copy,
            BRK             => sys::mem::brk,
            MPROTECT        => sys::ignore,
            MADVISE         => sys::ignore,
            CLOCK_GETTIME   => sys::time::clock_gettime_host, // certificate dates
            GETTIMEOFDAY    => sys::time::gettimeofday_host,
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
            CLONE           => sys::thread::clone, // threads only
            CLONE3          => sys::thread::clone3,
            FUTEX           => sys::thread::futex,
            EXIT            => sys::thread::exit_thread,
            GETTID          => sys::thread::gettid,
            GETPID          => sys::process::getpid,
            UNAME           => sys::process::uname,
            GETUID          => sys::process::getuid_root,
            GETEUID         => sys::process::getuid_root,
            GETGID          => sys::process::getuid_root,
            GETEGID         => sys::process::getuid_root,
            EXIT_GROUP      => sys::process::exit,
        });
        p.start_after(&Held);
        let d: &'static Downloads = Box::leak(Box::new(Downloads {
            cache,
            net,
            root,
            files,
            fetcher: p,
            sockets,
            queue: RefCell::default(),
            running: Cell::new(false),
            seen: Cell::new(0),
            nix: Cell::new(None),
            curl: Cell::new(None),
        }));
        purebin::kernel::register_subsystem(d);
        let nix = d.nix();
        let [curl_rec, cacert_rec] = &CURL_PATHS;
        let curl = nix.closure_from_cache(curl_rec.path());
        curl.binary_for(p, "bin/curl");
        d.curl.set(Some([curl, nix.closure_from_cache(cacert_rec.path())]));
        d
    }

    /// Its store ([`purebin_fetch::nix`](crate::nix)): its fetcher comes from
    /// it, and harnesses get programs from it (`Nix::new(downloads)`).
    pub fn nix(&'static self) -> &'static crate::nix::Nix {
        if let Some(n) = self.nix.get() {
            return n;
        }
        let n = crate::nix::Nix::create(self);
        self.nix.set(Some(n));
        self.files.mount("/nix/store", n.store());
        n
    }

    /// The file at `url` that hashes to `hash`, from the cache only: the
    /// fetcher's own store paths (it can't fetch them). Missing: it fails
    /// at once (logged).
    pub(crate) fn file_cached(&self, url: &str, hash: Hash) -> Rc<Fetch> {
        let state = match self.from_cache(&hash) {
            Some(data) => State::Here(data),
            None => {
                purebin::klog!("download: {url} isn't in the cache: the fetcher's own files are put there by xtask before boot (run the kernel with cargo xtask)");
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
        self.sockets.allow_outbound(dest);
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

    /// The `.tar.gz` at `url` whose SHA-256 is `sha256` (hex), unpacked
    /// ([`Archive`]).
    pub fn archive(&'static self, url: &'static str, sha256: &str) -> &'static Archive {
        let Hash::Sha256(h) = Hash::sha256_hex(sha256) else { unreachable!() };
        Archive::new(self, url, h)
    }

    /// A file with `hash` from the cache, checked.
    fn from_cache(&self, hash: &Hash) -> Option<Vec<u8>> {
        let blob = match (hash, hash.record()) {
            (Hash::Sha256(h), _) => hex(h).into_bytes(),
            (_, Some(record)) => {
                let r = self.cache.client.borrow_mut().read_file(&[b"downloads/", &record[..]].concat()).ok()?;
                r.strip_prefix(b"blob ")?.trim_ascii().to_vec()
            }
            (_, None) => return None,
        };
        // `get_blob` checked the SHA-256 (the blob's name).
        self.cache.get_blob(b"blobs", &blob).filter(|d| matches!(hash, Hash::Sha256(_)) || hash.matches(d))
    }

    /// Stores a fetched file (a failure only costs time next boot).
    fn store(&self, f: &Fetch, data: &[u8]) {
        let stored = self.cache.put_blob(b"blobs", data).and_then(|blob| match f.hash.record() {
            Some(record) => self.cache.put(b"downloads", &record, format!("blob {}\n", hex(&blob)).as_bytes()),
            None => Ok(()),
        });
        if let Err(e) = stored {
            purebin::klog!("download: storing {} in the cache failed: errno {}", f.url, e.0);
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
            let ips: Vec<String> = self.net.ips_of(host).iter().map(|ip| format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])).collect();
            if !ips.is_empty() {
                list += &format!("resolve = \"{host}:{port}:{}\"\n", ips.join(","));
            }
        }
        for (i, f) in queue.iter().enumerate() {
            list += &format!("url = {}\noutput = \"/out/{i}\"\n", quote(&f.url));
        }
        match &queue[..] {
            [f] => purebin::klog!("download: fetching {}", f.url),
            q => purebin::klog!("download: fetching {} files", q.len()),
        }
        drop(queue);
        self.root.file("/etc/hosts", leak(self.net.hosts_file()));
        self.root.file("/in/list", leak(list.into_bytes()));
        self.running.set(true);
        self.seen.set(0);
        if self.fetcher.is_waiting() { self.fetcher.start() } else { self.fetcher.restart() }
    }

    /// The run ended: checks and stores what the fetcher wrote.
    fn finish_run(&self, status: u32) {
        self.running.set(false);
        if status != 0 {
            purebin::klog!("download: the fetcher exited with {status}");
        }
        let (mut got, mut bytes, mut failed) = (0, 0, 0);
        let queue: Vec<Rc<Fetch>> = self.queue.borrow().clone();
        for f in queue {
            let State::Running(i) = *f.state.borrow() else { continue };
            let path = format!("out/{i}");
            // A copy: the fetcher's next run starts an empty layer.
            let ran = self.root.view(); // what the fetcher wrote
            let data = ran.lookup(path.as_bytes()).ok().and_then(|n| ran.contents(n)).map(|d| d.to_vec());
            let ok = match &data {
                Some(d) if f.hash.matches(d) => true,
                Some(d) => {
                    purebin::klog!("download: {} ({} bytes) doesn't match its {}", f.url, d.len(), f.hash.name());
                    false
                }
                None => {
                    purebin::klog!("download: the fetcher got nothing for {}", f.url);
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
        purebin::klog!("download: {got} files ({} KB), hashes match{}", bytes >> 10, if failed > 0 { format!("; {failed} couldn't be had") } else { String::new() });
    }
}

impl Subsystem for Downloads {
    fn keeps_alive(&self) -> bool {
        // Files wait for a run: for the names of the fetcher's hosts (DNS),
        // or for the round in which every layer has asked.
        !self.running.get() && self.missing() > 0
    }

    fn idle(&self) -> bool {
        if self.running.get() {
            let Some(status) = self.fetcher.exit_status() else { return false };
            self.finish_run(status);
            return true;
        }
        let missing = self.missing();
        if missing == 0 {
            return false;
        }
        if missing != self.seen.get() {
            self.seen.set(missing); // more may be asked for this round
            return false;
        }
        if !self.net.outbound_resolved() {
            return false;
        }
        // The fetcher itself comes from the store (the cache), loaded now
        // that a download needs it.
        let closures = self.curl.get().expect("download: the fetcher's closures");
        for c in closures {
            c.fetch();
        }
        if closures.iter().any(|c| c.failed()) {
            purebin::klog!("download: the fetcher (curl) can't start: {missing} files couldn't be had");
            for f in self.queue.borrow_mut().drain(..) {
                *f.state.borrow_mut() = State::Failed;
            }
            return true;
        }
        if !closures.iter().all(|c| c.ready()) {
            return false;
        }
        self.start_run();
        true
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


/// A file system filled later: a `Ram` swapped in once unpacked; read-only.
pub struct Later {
    ram: Cell<&'static Ram>,
}

impl Later {
    /// Empty until [`fill`](Self::fill)ed. Lives for the rest of the run.
    #[doc(hidden)]
    pub fn new() -> &'static Later {
        Box::leak(Box::new(Later { ram: Cell::new(Ram::new()) }))
    }

    #[doc(hidden)]
    pub fn fill(&self, ram: &'static Ram) {
        self.ram.set(ram);
    }

    /// The tree it shows now (to fill it in place).
    pub(crate) fn ram(&self) -> &'static Ram {
        self.ram.get()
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

/// OpenSSL's `OPENSSL_armcap` bits (`arm_arch.h`) for the features in
/// `hwcap` (`AT_HWCAP`): NEON, AES, SHA-1, SHA-256, PMULL, SHA-512, SM3,
/// SM4, SHA-3.
fn openssl_armcap(hwcap: u64) -> u64 {
    // (AT_HWCAP bit, OpenSSL bit)
    const MAP: [(u32, u32); 9] = [(1, 0), (3, 2), (5, 3), (6, 4), (4, 5), (21, 6), (18, 9), (19, 10), (17, 11)];
    MAP.iter().filter(|&&(hw, _)| hwcap >> hw & 1 == 1).fold(0, |caps, &(_, ssl)| caps | 1 << ssl)
}
