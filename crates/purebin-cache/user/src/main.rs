//! The action cache's proxy to a remote cache (`purebin_cache::open`):
//! it carries the kernel's gRPC calls to the remote cache (bazel-remote)
//! over HTTP/2 and their answers back, without looking into them (the
//! kernel encodes and decodes the messages).
//!
//! `cache-proxy <kernel address> <remote address> <batch descriptor> <answer descriptor>`.
//!
//! The kernel says a batch is ready on the connection (`u64` length);
//! the batch is the file open at the descriptor, mapped (not copied):
//! `u32` count, then per call `u16` path length and path, `u64` the size
//! of the blob if it's a zstd-compressed ByteStream read (else 0: its
//! answer is decompressed here, to one `ReadResponse`), `u64` body
//! length and body (gRPC-framed request messages). The calls of a batch
//! are made in order, up to [`AT_ONCE`] at once; each answer, as it comes, is written to the file open
//! at the answer descriptor, with one `write`: `u32` the call's index,
//! `u32` gRPC status (14 if the remote cache couldn't be reached in a few
//! tries, `RETRY_MS`; its connection is made again when it breaks), `u32`
//! count of response messages, each `u64` length and the message
//! (unframed); then the connection says so (`u64` its length). The
//! format's other side: `purebin-cache`'s `remote.rs`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::{Buf, BufMut, Bytes, BytesMut};
use h2::client::SendRequest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// A line per batch on stderr, with times (the kernel's clock).
const TIMELINE: bool = false;

/// How many calls are made at once. bazel-remote takes memory for each it
/// answers (a record written: about 0.8 MB) and keeps it for minutes: the
/// 3,289 records of a map's runs, written in one batch, took 2.5 GB of the
/// host's.
const AT_ONCE: usize = 128;

/// Milliseconds on the monotonic clock (the kernel's uptime).
fn now_ms() -> f64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a plain clock read into a local.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as f64 * 1e3 + t.tv_nsec as f64 / 1e6
}

/// gRPC statuses the proxy gives itself.
const INTERNAL: u32 = 13;
const UNAVAILABLE: u32 = 14;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(kernel), Some(remote), Some(fd), Some(answers)) = (args.get(1).and_then(|a| a.parse().ok()), args.get(2).and_then(|a| a.parse().ok()), args.get(3).and_then(|a| a.parse().ok()), args.get(4).and_then(|a| a.parse::<i32>().ok())) else {
        eprintln!("usage: cache-proxy <kernel address> <remote address> <batch descriptor> <answer descriptor>");
        std::process::exit(2);
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build().expect("cache-proxy: a runtime");
    // SAFETY: the kernel opened this descriptor for us; nothing else uses it.
    let answers = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(answers) };
    if let Err(e) = rt.block_on(run(kernel, remote, fd, answers)) {
        eprintln!("cache-proxy: {e}");
        std::process::exit(1);
    }
}

async fn run(kernel: SocketAddr, remote: SocketAddr, fd: i32, mut answers: std::fs::File) -> Result<(), String> {
    let mut k = TcpStream::connect(kernel).await.map_err(|e| format!("connecting to the kernel at {kernel}: {e}"))?;
    k.set_nodelay(true).ok();
    let grpc = Grpc::new(remote);
    loop {
        let len = match k.read_u64().await {
            Ok(n) => n as usize,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(format!("reading from the kernel: {e}")),
        };
        let t0 = now_ms();
        let calls = parse(map(fd, len)?).ok_or("a malformed batch from the kernel")?;
        let n = calls.len();
        let call = |(i, (path, size, body)): (usize, (String, u64, Bytes))| {
            let g = grpc.clone();
            async move {
                let t = now_ms();
                let mut reply = g.call(&path, body).await;
                let received = now_ms() - t;
                let compressed: usize = reply.1.iter().map(|m| m.len()).sum();
                let u = now_ms();
                if size > 0 && reply.0 == 0 {
                    reply = match unzstd(&reply.1, size) {
                        Ok(m) => (0, vec![m]),
                        Err(e) => {
                            eprintln!("cache-proxy: {path}: {e}");
                            (INTERNAL, Vec::new())
                        }
                    };
                }
                (i, reply, path, received, compressed, now_ms() - u)
            }
        };
        let mut waiting = calls.into_iter().enumerate().map(call);
        let mut tasks: tokio::task::JoinSet<_> = waiting.by_ref().take(AT_ONCE).collect();
        let (mut answered, mut first, mut slowest) = (0, None, (String::new(), 0.0));
        let (mut compressed, mut unzstd_ms, mut write_ms) = (0, 0.0, 0.0);
        while let Some(done) = tasks.join_next().await {
            let (i, (status, messages), path, took, c, u) = done.map_err(|e| format!("a call: {e}"))?;
            if let Some(next) = waiting.next() {
                tasks.spawn(next);
            }
            compressed += c;
            unzstd_ms += u;
            let w = now_ms();
            let mut out = BytesMut::new();
            out.put_u32(i as u32);
            out.put_u32(status);
            out.put_u32(messages.len() as u32);
            for m in messages {
                out.put_u64(m.len() as u64);
                out.put_slice(&m);
            }
            // A file in the kernel: the write is a copy, it never waits.
            std::io::Write::write_all(&mut answers, &out).map_err(|e| format!("answering the kernel: {e}"))?;
            k.write_u64(out.len() as u64).await.map_err(|e| format!("answering the kernel: {e}"))?;
            answered += out.len();
            write_ms += now_ms() - w;
            first.get_or_insert(now_ms());
            if took > slowest.1 {
                slowest = (path, took);
            }
        }
        if TIMELINE {
            let first = first.unwrap_or(t0);
            eprintln!("cache-proxy: batch at {t0:.1} ms: {n} calls, {} KiB; first answered at {first:.1} ms, last at {:.1} ms (slowest {} {:.1} ms); {} KiB received, {unzstd_ms:.1} ms decompressing, {write_ms:.1} ms answering, {} KiB", len >> 10, now_ms(), slowest.0, slowest.1, compressed >> 10, answered >> 10);
        }
    }
}

/// The batch file's first `len` bytes, mapped read-only; unmapped when
/// the last `Bytes` of it goes.
fn map(fd: i32, len: usize) -> Result<Bytes, String> {
    struct Map(*const u8, usize);
    // SAFETY: the mapping is read-only and never changes while mapped.
    unsafe impl Send for Map {}
    unsafe impl Sync for Map {}
    impl AsRef<[u8]> for Map {
        fn as_ref(&self) -> &[u8] {
            // SAFETY: `self.1` bytes mapped at `self.0` until dropped.
            unsafe { std::slice::from_raw_parts(self.0, self.1) }
        }
    }
    impl Drop for Map {
        fn drop(&mut self) {
            // SAFETY: our own mapping.
            unsafe { libc::munmap(self.0 as *mut _, self.1) };
        }
    }
    // SAFETY: a fresh read-only private mapping of the kernel's file.
    let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, fd, 0) };
    if p == libc::MAP_FAILED {
        return Err(format!("mapping the batch: {}", std::io::Error::last_os_error()));
    }
    Ok(Bytes::from_owner(Map(p as *const u8, len)))
}

/// A batch's calls: path, the size of a compressed read's blob (else
/// 0), body (slices of the mapping).
fn parse(mut b: Bytes) -> Option<Vec<(String, u64, Bytes)>> {
    let take = |b: &mut Bytes, n: usize| if b.remaining() >= n { Some(b.split_to(n)) } else { None };
    let n = take(&mut b, 4)?.get_u32();
    let mut calls = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let plen = take(&mut b, 2)?.get_u16() as usize;
        let path = String::from_utf8(take(&mut b, plen)?.to_vec()).ok()?;
        let size = take(&mut b, 8)?.get_u64();
        let blen = take(&mut b, 8)?.get_u64() as usize;
        calls.push((path, size, take(&mut b, blen)?));
    }
    Some(calls)
}

/// A compressed ByteStream read's answer (`ReadResponse`s, their `data`
/// the zstd stream) decompressed: one `ReadResponse` with the blob, which
/// must be `size` bytes.
fn unzstd(messages: &[Bytes], size: u64) -> Result<Bytes, String> {
    const DATA: u8 = 10 << 3 | 2; // `ReadResponse.data`, length-delimited
    let mut compressed = Vec::new();
    for m in messages {
        let mut b = &m[..];
        while !b.is_empty() {
            let key = varint(&mut b).ok_or("a malformed ReadResponse")?;
            let len = varint(&mut b).ok_or("a malformed ReadResponse")? as usize;
            if key != DATA as u64 || len > b.len() {
                return Err("an unexpected ReadResponse".into());
            }
            compressed.extend_from_slice(&b[..len]);
            b = &b[len..];
        }
    }
    let mut head = vec![DATA];
    put_varint(&mut head, size);
    let mut out = Vec::with_capacity(head.len() + size as usize);
    out.extend_from_slice(&head);
    ruzstd::decoding::FrameDecoder::new().decode_all_to_vec(&compressed, &mut out).map_err(|e| format!("zstd: {e}"))?;
    if out.len() - head.len() != size as usize {
        return Err(format!("zstd: {} bytes, not {size}", out.len() - head.len()));
    }
    Ok(Bytes::from(out))
}

fn varint(b: &mut &[u8]) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = b.split_first()?;
        *b = rest;
        v |= ((byte & 0x7f) as u64) << shift;
        if byte < 0x80 {
            return Some(v);
        }
    }
    None
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Waits before each try of a call after the first: one that fails
/// without an answer (the connection broke or couldn't be made) or with
/// UNAVAILABLE is made again, on a new connection if that one broke, so
/// the remote cache restarting or the Mac sleeping costs a few seconds,
/// not every later call.
const RETRY_MS: [u64; 3] = [200, 1000, 3000];
/// The longest connecting and the HTTP/2 handshake take.
const CONNECT_MS: u64 = 5000;

/// A gRPC channel to the remote cache: one HTTP/2 connection at a time,
/// made when a call needs one and the last broke (or none was made).
#[derive(Clone)]
struct Grpc {
    remote: SocketAddr,
    conn: Arc<tokio::sync::Mutex<Option<Conn>>>,
}

/// An HTTP/2 connection to the remote cache.
#[derive(Clone)]
struct Conn {
    send: SendRequest<Bytes>,
    /// Set once it broke: it ended, or a call on it failed.
    broken: Arc<AtomicBool>,
}

impl Grpc {
    fn new(remote: SocketAddr) -> Grpc {
        Grpc { remote, conn: Arc::default() }
    }

    /// The connection, made again if it broke. Calls at once wait for
    /// the one making it.
    async fn conn(&self) -> Result<Conn, String> {
        let mut conn = self.conn.lock().await;
        if let Some(c) = conn.as_ref().filter(|c| !c.broken.load(Ordering::Relaxed)) {
            return Ok(c.clone());
        }
        let made = tokio::time::timeout(Duration::from_millis(CONNECT_MS), Conn::connect(self.remote))
            .await
            .unwrap_or_else(|_| Err(format!("connecting to the remote cache at {}: timed out", self.remote)));
        match &made {
            Ok(c) => {
                if conn.replace(c.clone()).is_some() {
                    eprintln!("cache-proxy: connected to the remote cache again");
                }
            }
            Err(e) => eprintln!("cache-proxy: {e}"),
        }
        made
    }

    /// Calls `path` with `body` (framed request messages): the gRPC
    /// status and the response messages; UNAVAILABLE once every try
    /// failed ([`RETRY_MS`]).
    async fn call(&self, path: &str, body: Bytes) -> (u32, Vec<Bytes>) {
        let mut waits = RETRY_MS.iter();
        loop {
            // A connection that can't be made is said by `conn`.
            if let Ok(c) = self.conn().await {
                match c.call(&self.remote.to_string(), path, body.clone()).await {
                    Ok((UNAVAILABLE, _)) => {}
                    Ok(r) => return r,
                    Err(e) => {
                        if !c.broken.swap(true, Ordering::Relaxed) {
                            eprintln!("cache-proxy: {path}: {e}");
                        }
                    }
                }
            }
            let Some(&ms) = waits.next() else {
                eprintln!("cache-proxy: {path}: failed {} times", RETRY_MS.len() + 1);
                return (UNAVAILABLE, Vec::new());
            };
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
    }
}

impl Conn {
    async fn connect(remote: SocketAddr) -> Result<Conn, String> {
        let tcp = TcpStream::connect(remote).await.map_err(|e| format!("connecting to the remote cache at {remote}: {e}"))?;
        tcp.set_nodelay(true).ok();
        let (send, conn) = h2::client::Builder::new()
            .initial_window_size(16 << 20)
            .initial_connection_window_size(64 << 20)
            .max_frame_size(1 << 20)
            .handshake(tcp)
            .await
            .map_err(|e| format!("HTTP/2 with the remote cache: {e}"))?;
        let broken = Arc::new(AtomicBool::new(false));
        let b = broken.clone();
        tokio::spawn(async move {
            if let Err(e) = conn.await {
                eprintln!("cache-proxy: the connection to the remote cache ended: {e}");
            }
            b.store(true, Ordering::Relaxed);
        });
        Ok(Conn { send, broken })
    }

    /// One try of a call: `Err` if it got no answer.
    async fn call(&self, authority: &str, path: &str, body: Bytes) -> Result<(u32, Vec<Bytes>), h2::Error> {
        let request = http::Request::builder()
            .method("POST")
            .uri(format!("http://{authority}{path}"))
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .body(())
            .expect("a request");
        let mut send = self.send.clone().ready().await?;
        let (response, mut stream) = send.send_request(request, false)?;
        stream.send_data(body, true)?;
        let response = response.await?;
        if let Some(status) = grpc_status(response.headers()) {
            return Ok((status, Vec::new())); // only trailers
        }
        let mut recv = response.into_body();
        let mut buf = BytesMut::new();
        let mut out = Vec::new();
        while let Some(chunk) = recv.data().await {
            let chunk = chunk?;
            recv.flow_control().release_capacity(chunk.len())?;
            buf.put_slice(&chunk);
            while buf.len() >= 5 {
                let len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
                if buf.len() < 5 + len {
                    break;
                }
                if buf[0] != 0 {
                    eprintln!("cache-proxy: {path}: a compressed message");
                    return Ok((INTERNAL, Vec::new()));
                }
                buf.advance(5);
                out.push(buf.split_to(len).freeze());
            }
        }
        let status = match recv.trailers().await? {
            Some(t) => grpc_status(&t).unwrap_or(INTERNAL),
            None => INTERNAL,
        };
        Ok((status, out))
    }
}

/// The `grpc-status` in `h`, if there is one.
fn grpc_status(h: &http::HeaderMap) -> Option<u32> {
    h.get("grpc-status")?.to_str().ok()?.parse().ok()
}
