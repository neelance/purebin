//! The action cache's remote cache ([`open`](crate::open)): the REAPI
//! messages the cache sends, encoded here with prost (`msg.rs`), and the
//! kernel's end of its proxy, `bin/cache-proxy`, a program built from
//! `user/`. Its route is how xtask runs the kernel, which says so in
//! fw_cfg:
//! - `opt/purebin/remote-cache`, bazel-remote's port on the host: the
//!   proxy carries gRPC calls to bazel-remote and their answers back.
//! - `opt/purebin/gcs-tokens`, the port of xtask's access tokens: the proxy
//!   answers them itself from the bucket the harness names
//!   (`host_cache!(gcs: ..)`), with nothing on the host but the tokens.
//!
//! On either route, the proxy fetches files the kernel can't have any
//! other way, from the hosts named with [`Cache::fetch_from`]
//! (`/purebin.Fetch/Get`, a call like the others: its request message the
//! URL, its response message the file). The kernel checks what it gets.
//!
//! Before its first batch the kernel tells the proxy where its hosts
//! (storage.googleapis.com, those it fetches from) are, once their names
//! resolved: `u64` length, then a line per host, the name and its
//! addresses, separated by spaces.
//!
//! A batch of calls is a file the kernel makes in page frames
//! (`BatchFile`). The proxy has it open (its descriptor is an argument)
//! and maps it, so the requests' bytes aren't copied to it. Its format:
//! `u32` count, then per call:
//! - `u16` path length and path
//!   (`/build.bazel.remote.execution.v2.ActionCache/GetActionResult`);
//! - `u64` size of the blob a compressed ByteStream read returns, 0 for
//!   every other call (the proxy answers one `ReadResponse` with the blob
//!   decompressed);
//! - `u64` body length and body: the request messages, gRPC-framed (`u8`
//!   0, `u32` length, message).
//!
//! The kernel says a batch is there over a connection the proxy made to
//! it (`u64` the batch's length). The proxy makes the calls in order, up
//! to its `AT_ONCE` at once, and writes each answer as it comes to another
//! file the kernel made (`AnswerFile`, its descriptor the next argument),
//! in as many `write`s as it takes:
//! - `u32` the call's index;
//! - `u32` gRPC status (0 OK; 14 the remote cache wasn't reached in the
//!   proxy's tries);
//! - `u32` count of response messages, each `u64` length and message.
//!
//! Then it says so on the connection (`u64` the answer's length), and the
//! kernel reads the answer where it is. One batch at a time.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::ops::Range;
use core::str;

use prost::Message;
use prost::encoding::{WireType, encode_key, encode_varint, encoded_len_varint, key_len};
use purebin_machine::{Bytes, Ctx, Errno, Kernel, Process, clock, kernel_args, leak_str};
use purebin_net::{HostOutbound, KernelConn, KernelListener, Net, Sockets};
use purebin_posix::fd::{Fds, O_RDONLY, Open, OpenFile, S_IFREG, Stat};
use purebin_posix::poll::Poll;
use purebin_posix::{fd, mem, process, random, signal, thread, time};

use crate::msg;

/// The host from inside the VM, at gvproxy's address for its 127.0.0.1:
/// bazel-remote, or xtask's access tokens, at the port xtask gives
/// (`opt/purebin/remote-cache`, `opt/purebin/gcs-tokens`). Not
/// `outbound!` records: xtask sets them up for `host_cache!`'s.
const HOST: &str = "10.0.2.100";
/// Where the proxy reaches a bucket.
const GCS: &str = "storage.googleapis.com";

/// The port the kernel listens on for the proxy, in the harness's `Net`.
const PORT: u16 = 9092;

/// gRPC status: not found.
pub(crate) const NOT_FOUND: u32 = 5;
/// gRPC status: the remote cache wasn't reached, or the proxy is gone.
pub(crate) const UNAVAILABLE: u32 = 14;

/// The methods called, as gRPC paths.
pub(crate) const FIND_MISSING: &str =
    "/build.bazel.remote.execution.v2.ContentAddressableStorage/FindMissingBlobs";
pub(crate) const UPDATE_BLOBS: &str =
    "/build.bazel.remote.execution.v2.ContentAddressableStorage/BatchUpdateBlobs";
pub(crate) const READ_BLOBS: &str =
    "/build.bazel.remote.execution.v2.ContentAddressableStorage/BatchReadBlobs";
pub(crate) const GET_RESULT: &str = "/build.bazel.remote.execution.v2.ActionCache/GetActionResult";
pub(crate) const UPDATE_RESULT: &str =
    "/build.bazel.remote.execution.v2.ActionCache/UpdateActionResult";
pub(crate) const READ: &str = "/google.bytestream.ByteStream/Read";
pub(crate) const WRITE: &str = "/google.bytestream.ByteStream/Write";
pub(crate) const FETCH: &str = "/purebin.Fetch/Get";

pub(crate) fn digest(hash: &[u8], size: u64) -> msg::Digest {
    msg::Digest {
        hash: String::from_utf8_lossy(hash).into_owned(),
        size_bytes: size as i64,
    }
}

/// A record's key as an action digest: the key (a SHA-256, hex) with a
/// nominal size of 1. The server looks records up by hash, and size 0 is
/// only for the empty blob's.
pub(crate) fn record_digest(key: &[u8]) -> msg::Digest {
    digest(key, 1)
}

/// Appends `m` gRPC-framed to `body`.
pub(crate) fn frame(body: &mut Vec<u8>, m: &impl Message) {
    frame_with(body, m.encoded_len(), |b| m.encode_raw(b));
}

/// Appends `bytes` as a gRPC frame: a message that isn't protobuf.
pub(crate) fn frame_bytes(body: &mut Vec<u8>, bytes: &[u8]) {
    frame_with(body, bytes.len(), |b| b.extend_from_slice(bytes));
}

/// Appends a gRPC frame of `len` bytes, which `write` appends.
fn frame_with(body: &mut Vec<u8>, len: usize, write: impl FnOnce(&mut Vec<u8>)) {
    body.push(0); // not compressed
    body.extend_from_slice(&(len as u32).to_be_bytes());
    let start = body.len();
    write(body);
    debug_assert_eq!(body.len() - start, len);
}

/// Appends the header of length-delimited field `tag` of `len` bytes.
fn delimited(b: &mut Vec<u8>, tag: u32, len: usize) {
    encode_key(tag, WireType::LengthDelimited, b);
    encode_varint(len as u64, b);
}

fn delimited_len(tag: u32, len: usize) -> usize {
    key_len(tag) + encoded_len_varint(len as u64) + len
}

/// A `BatchUpdateBlobsRequest` of `blobs` (hash, bytes), gRPC-framed.
pub(crate) fn update_blobs(body: &mut Vec<u8>, blobs: &[(&[u8], &[u8])]) {
    let parts: Vec<(msg::Digest, usize)> = blobs
        .iter()
        .map(|(hash, data)| {
            let d = digest(hash, data.len() as u64);
            let len = delimited_len(1, d.encoded_len()) + delimited_len(2, data.len());
            (d, len)
        })
        .collect();
    let total: usize = parts.iter().map(|(_, len)| delimited_len(2, *len)).sum();
    frame_with(body, total, |b| {
        for ((d, len), (_, data)) in parts.iter().zip(blobs) {
            delimited(b, 2, *len); // a request
            delimited(b, 1, d.encoded_len());
            d.encode_raw(b);
            delimited(b, 2, data.len());
            b.extend_from_slice(data);
        }
    });
}

/// A `WriteRequest` (`head` and `data`), gRPC-framed.
pub(crate) fn write_request(body: &mut Vec<u8>, head: &msg::WriteHead, data: &[u8]) {
    let len = head.encoded_len() + delimited_len(10, data.len());
    frame_with(body, len, |b| {
        head.encode_raw(b);
        delimited(b, 10, data.len());
        b.extend_from_slice(data);
    });
}

/// A call: a method's path and its request messages, gRPC-framed.
pub(crate) struct Call {
    pub path: &'static str,
    pub body: Vec<u8>,
    /// For a ByteStream read of a zstd-compressed blob
    /// (`compressed-blobs/zstd/`), the size the proxy decompresses it to;
    /// else 0.
    pub unzstd: u64,
}

/// A call's answer: its gRPC status, and where its response messages are
/// in the batch's answers.
pub(crate) struct Reply {
    pub status: u32,
    answers: Rc<Vec<u8>>,
    messages: Vec<Range<usize>>,
}

impl Reply {
    /// The answer of a call that wasn't made, or whose answer was lost.
    pub(crate) fn unavailable() -> Reply {
        Reply {
            status: UNAVAILABLE,
            answers: Rc::new(Vec::new()),
            messages: Vec::new(),
        }
    }

    /// The first response message, decoded, if the call succeeded.
    pub(crate) fn decode<M: Message + Default>(&self) -> Option<M> {
        if self.status != 0 {
            return None;
        }
        M::decode(self.messages().next()?).ok()
    }

    /// The response messages.
    pub(crate) fn messages(&self) -> impl Iterator<Item = &[u8]> {
        self.messages.iter().map(|r| &self.answers[r.clone()])
    }
}

/// What the proxy wrote that the kernel hasn't taken yet, as written: a
/// stream of answers, a write a chunk (a write may be split, as for any
/// file). Each answer is taken once the proxy says it's there, by its
/// length ([`take`](Self::take)).
struct AnswerFile(RefCell<VecDeque<Vec<u8>>>);

impl AnswerFile {
    /// The next `len` bytes written, or fewer if fewer are there.
    fn take(&self, len: usize) -> Vec<u8> {
        let mut q = self.0.borrow_mut();
        let mut out: Vec<u8> = Vec::new();
        while out.len() < len {
            let Some(mut c) = q.pop_front() else { break };
            let need = len - out.len();
            if c.len() > need {
                q.push_front(c.split_off(need));
            }
            if out.is_empty() {
                out = c; // an answer in one write isn't copied
            } else {
                out.extend_from_slice(&c);
            }
        }
        out
    }
}

impl OpenFile for AnswerFile {
    fn write(&self, _ctx: &mut Ctx<'_>, buf: &[u8], _off: usize) -> Result<usize, Errno> {
        let mut v = Vec::new();
        v.try_reserve_exact(buf.len()).map_err(|_| Errno::ENOMEM)?;
        v.extend_from_slice(buf);
        self.0.borrow_mut().push_back(v);
        Ok(buf.len())
    }
    fn stat(&self) -> Stat {
        let size = self.0.borrow().iter().map(Vec::len).sum::<usize>();
        Stat {
            mode: S_IFREG | 0o200,
            nlink: 1,
            size: size as i64,
            blksize: 4096,
            ..Stat::default()
        }
    }
}

/// The batch file the proxy maps: the current batch's bytes, in page
/// frames that `mmap` maps in place.
struct BatchFile(RefCell<Bytes>);

impl OpenFile for BatchFile {
    fn read(&self, buf: &mut [u8], off: usize) -> Result<usize, Errno> {
        Ok(fd::copy_at(self.0.borrow().as_slice(), off, buf))
    }
    fn seekable(&self) -> bool {
        true
    }
    fn stat(&self) -> Stat {
        Stat {
            mode: S_IFREG | 0o444,
            nlink: 1,
            size: self.0.borrow().len() as i64,
            blksize: 4096,
            ..Stat::default()
        }
    }
    fn contents(&self) -> Option<Bytes> {
        Some(self.0.borrow().clone())
    }
}

pub(crate) struct Remote {
    listener: KernelListener,
    conn: RefCell<Option<KernelConn>>,
    file: Rc<BatchFile>,
    answers: Rc<AnswerFile>,
    /// Bytes for the proxy not taken yet: the notice of a batch.
    out: RefCell<Vec<u8>>,
    /// Bytes from the proxy not parsed yet.
    input: RefCell<Vec<u8>>,
    /// Batches sent, their bytes, and the bytes of the answers.
    pub(crate) batches: Cell<u64>,
    pub(crate) sent: Cell<u64>,
    pub(crate) received: Cell<u64>,
    /// When the proxy connected (`uptime_ns`); 0 if it never did.
    pub(crate) connected: Cell<u64>,
    /// The batch in flight: which of its calls are answered, how many.
    flight: RefCell<Option<(Vec<bool>, usize)>>,
    /// The proxy's process.
    proxy: &'static Process,
    /// No answer can come: the proxy's process ended (connected or not) or
    /// it closed its connection. Every call fails, `UNAVAILABLE`; set only
    /// in `pump`.
    gone: Cell<bool>,
    /// The proxy's sockets: where it may connect.
    sockets: &'static Sockets,
    /// Until the proxy is told where its hosts are: the `Net` that
    /// resolves them. Nothing else is sent before.
    tell: Cell<Option<&'static Net>>,
    /// The hosts it reaches (storage.googleapis.com, those it fetches
    /// from), named in its hello.
    hosts: RefCell<Vec<&'static str>>,
}

impl Remote {
    /// Starts the proxy in `net`, connecting to the kernel and to the
    /// remote cache: bazel-remote on the host, or `bucket` itself, as xtask
    /// says.
    pub(crate) fn start(k: &mut Kernel, net: &'static Net, bucket: Option<&'static str>) -> Remote {
        let listener = net
            .listen_in_kernel(PORT)
            .expect("cache: the proxy's port is taken");
        let file = Rc::new(BatchFile(RefCell::new(Bytes::EMPTY)));
        let port = |name: &[u8]| {
            kernel_args::from_host(name)
                .and_then(|t| str::from_utf8(&t).ok()?.trim().parse::<u16>().ok())
        };
        let host = |port: u16| -> (&'static HostOutbound, &'static str) {
            (
                Box::leak(Box::new(HostOutbound::new(HOST, port))),
                leak_str(alloc::format!("{HOST}:{port}").as_bytes()),
            )
        };
        let kernel = leak_str(alloc::format!("127.0.0.1:{PORT}").as_bytes());
        // Its descriptors for the batch and answer files are 3 and 4,
        // after stdin, stdout and stderr; checked below.
        let (argv, allowed): (&'static [&'static str], Vec<&'static HostOutbound>) =
            if let Some(remote) = port(b"opt/purebin/remote-cache") {
                let (address, to) = host(remote);
                let argv = ["cache-proxy", kernel, "3", "4", "grpc", to];
                (Box::leak(Box::new(argv)), alloc::vec![address])
            } else if let Some(tokens) = port(b"opt/purebin/gcs-tokens") {
                let bucket =
                    bucket.expect("cache: xtask gave a bucket's route, the cache has none");
                let (address, to) = host(tokens);
                let argv = ["cache-proxy", kernel, "3", "4", "gcs", bucket, to];
                let gcs: &'static HostOutbound = Box::leak(Box::new(HostOutbound::new(GCS, 443)));
                (Box::leak(Box::new(argv)), alloc::vec![address, gcs])
            } else {
                panic!("cache: no remote cache from xtask");
            };
        let p = k
            .process(
                purebin_machine::include_aligned!("../bin/cache-proxy"),
                argv,
            )
            .named("cache-proxy");
        p.helper(); // it waits for the host while the kernel runs
        k.serve(p); // runs for as long as the kernel does
        let fds = Fds::new(p);
        let fd = fds
            .install(Open::new(file.clone(), O_RDONLY), false)
            .expect("cache: the proxy's batch file");
        assert_eq!(fd, 3, "cache: the proxy's batch file isn't descriptor 3");
        let answers = Rc::new(AnswerFile(RefCell::new(VecDeque::new())));
        let fd = fds
            .install(Open::new(answers.clone(), fd::O_WRONLY), false)
            .expect("cache: the proxy's answer file");
        assert_eq!(fd, 4, "cache: the proxy's answer file isn't descriptor 4");
        let sockets = Sockets::new(net, fds);
        let mut hosts = Vec::new();
        for a in allowed {
            sockets.allow_outbound(a);
            if a.host() == GCS {
                hosts.push(GCS);
            }
        }
        sockets.register(p);
        let poll = Poll::new(fds);
        process::startup(p);
        fd::heap(p, fds); // the batch file mapped
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            // Rust's runtime and musl: memory, signals; random keys for
            // its hash maps and TLS (nothing secret from the kernel); its
            // clock.
            MREMAP         => mem::mremap_copy,
            MPROTECT       => purebin_posix::ignore,
            RT_SIGACTION   => signal::rt_sigaction_ignore,
            RT_SIGPROCMASK => signal::rt_sigprocmask_ignore,
            SIGALTSTACK    => signal::sigaltstack_ignore,
            GETRANDOM      => random::getrandom,
            CLOCK_GETTIME  => time::clock_gettime,
            GETTID         => thread::gettid,
            FCNTL          => fds.fcntl(),
            // tokio's reactor.
            PPOLL          => poll.ppoll(),
            EVENTFD2       => poll.eventfd2(),
            EPOLL_CREATE1  => poll.epoll_create1(),
            EPOLL_CTL      => poll.epoll_ctl(),
            EPOLL_PWAIT    => poll.epoll_pwait(),
        });
        Remote {
            listener,
            conn: RefCell::new(None),
            file,
            answers,
            out: RefCell::default(),
            input: RefCell::default(),
            batches: Cell::new(0),
            sent: Cell::new(0),
            received: Cell::new(0),
            connected: Cell::new(0),
            flight: RefCell::new(None),
            proxy: p,
            gone: Cell::new(false),
            sockets,
            tell: Cell::new(Some(net)),
            hosts: RefCell::new(hosts),
        }
    }

    /// Lets the proxy fetch files from `dest` (HTTPS, port 443). Only
    /// before the kernel runs: the proxy learns its hosts once.
    pub(crate) fn fetch_from(&self, dest: &'static HostOutbound) {
        assert!(
            self.tell.get().is_some(),
            "cache: hosts to fetch from are named in setup"
        );
        assert_eq!(dest.port(), 443, "cache: the proxy fetches over HTTPS only");
        let mut hosts = self.hosts.borrow_mut();
        if !hosts.contains(&dest.host()) {
            self.sockets.allow_outbound(dest);
            hosts.push(dest.host());
        }
    }

    /// True while a batch is in flight.
    pub(crate) fn busy(&self) -> bool {
        self.flight.borrow().is_some()
    }

    /// Sends a batch of `calls` while none is in flight: their bytes become
    /// the batch file. False, sending nothing, if RAM is short.
    pub(crate) fn send(&self, calls: &[Call]) -> bool {
        assert!(!self.busy());
        let len = 4 + calls
            .iter()
            .map(|c| 2 + c.path.len() + 8 + 8 + c.body.len())
            .sum::<usize>();
        let Some(mut bytes) = Bytes::alloc(len) else {
            return false;
        };
        let mut at = 0;
        let mut put = |b: &[u8]| {
            bytes.write_at(at, b);
            at += b.len();
        };
        put(&(calls.len() as u32).to_be_bytes());
        for c in calls {
            put(&(c.path.len() as u16).to_be_bytes());
            put(c.path.as_bytes());
            put(&c.unzstd.to_be_bytes());
            put(&(c.body.len() as u64).to_be_bytes());
            put(&c.body);
        }
        *self.file.0.borrow_mut() = bytes;
        self.out
            .borrow_mut()
            .extend_from_slice(&(len as u64).to_be_bytes());
        *self.flight.borrow_mut() = Some((alloc::vec![false; calls.len()], 0));
        self.batches.set(self.batches.get() + 1);
        self.sent.set(self.sent.get() + len as u64);
        true
    }

    /// Moves bytes both ways and gives each answer that came to `answer`,
    /// with its call's index. True if anything moved.
    pub(crate) fn pump(&self, answer: &mut dyn FnMut(usize, Reply)) -> bool {
        let mut moved = false;
        let mut conn = self.conn.borrow_mut();
        if conn.is_none() && !self.gone.get() {
            *conn = self.listener.accept();
            moved |= conn.is_some();
            if conn.is_some() {
                self.connected.set(clock::uptime_ns());
            }
        }
        if let Some(c) = conn.as_ref() {
            let mut out = self.out.borrow_mut();
            if let Some(net) = self.tell.get()
                && net.outbound_resolved()
            {
                let mut text = String::new();
                for host in self.hosts.borrow().iter() {
                    text.push_str(host);
                    for ip in net.ips_of(host) {
                        text.push_str(&alloc::format!(" {}", core::net::Ipv4Addr::from(ip)));
                    }
                    text.push('\n');
                }
                let mut hello = (text.len() as u64).to_be_bytes().to_vec();
                hello.extend_from_slice(text.as_bytes());
                out.splice(0..0, hello);
                self.tell.set(None);
            }
            if !out.is_empty() && self.tell.get().is_none() {
                let n = c.write(&out);
                out.drain(..n);
                moved |= n > 0;
            }
            let mut input = self.input.borrow_mut();
            let before = input.len();
            if !c.read(&mut input) && !self.gone.replace(true) {
                purebin_machine::klog!("cache: the proxy closed its connection");
            }
            moved |= input.len() > before;
        }
        drop(conn);
        // After the connection's last bytes are read: what it answered
        // counts, the rest fails.
        if let Some(e) = self.proxy.ended()
            && !self.gone.replace(true)
        {
            purebin_machine::klog!("cache: the proxy ended ({e:?}): every call fails");
        }
        let mut flight = self.flight.borrow_mut();
        let Some((answered, done)) = flight.as_mut() else {
            return moved;
        };
        let mut input = self.input.borrow_mut();
        let mut taken = 0;
        // The proxy's notices: an answer is in the answer file.
        while let Some(b) = input.get(taken..taken + 8) {
            let len = u64::from_be_bytes(b.try_into().unwrap()) as usize;
            taken += 8;
            let a = self.answers.take(len);
            if a.is_empty() {
                purebin_machine::klog!("cache: the proxy said an answer is there, wrote none");
                continue;
            }
            self.received.set(self.received.get() + a.len() as u64);
            if a.len() != len {
                purebin_machine::klog!(
                    "cache: the proxy said {len} bytes of an answer, wrote {}",
                    a.len()
                );
            }
            let index = a
                .get(..4)
                .map(|b| u32::from_be_bytes(b.try_into().unwrap()) as usize);
            let reply = parse(&Rc::new(a), 4);
            match index.filter(|&i| answered.get(i) == Some(&false)) {
                Some(i) => {
                    answered[i] = true;
                    *done += 1;
                    answer(i, reply.unwrap_or_else(Reply::unavailable));
                }
                None => {
                    purebin_machine::klog!("cache: the proxy answered a call that isn't waiting")
                }
            }
            moved = true;
        }
        input.drain(..taken);
        drop(input);
        if self.gone.get() {
            for (i, a) in answered.iter_mut().enumerate() {
                if !*a {
                    *a = true;
                    *done += 1;
                    answer(i, Reply::unavailable());
                    moved = true;
                }
            }
        }
        if *done == answered.len() {
            *flight = None;
            *self.file.0.borrow_mut() = Bytes::EMPTY; // the proxy's mapping held it while mapped
        }
        moved
    }
}

/// The answer at `at` in `answers`; `None` if it isn't all there.
fn parse(answers: &Rc<Vec<u8>>, at: usize) -> Option<Reply> {
    let b = answers.as_slice();
    let u32_at = |at: usize| {
        b.get(at..at + 4)
            .map(|x| u32::from_be_bytes(x.try_into().unwrap()))
    };
    let u64_at = |at: usize| {
        b.get(at..at + 8)
            .map(|x| u64::from_be_bytes(x.try_into().unwrap()) as usize)
    };
    let status = u32_at(at)?;
    let count = u32_at(at + 4)? as usize;
    let mut messages = Vec::with_capacity(count);
    let mut at = at + 8;
    for _ in 0..count {
        let len = u64_at(at)?;
        let start = at + 8;
        let end = start.checked_add(len).filter(|&e| e <= b.len())?;
        messages.push(start..end);
        at = end;
    }
    (at == b.len()).then(|| Reply {
        status,
        answers: answers.clone(),
        messages,
    })
}
