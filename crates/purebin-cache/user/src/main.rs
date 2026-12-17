//! The action cache's proxy to a remote cache (`purebin_cache::open`):
//! it carries the kernel's gRPC calls to the remote cache (bazel-remote)
//! over HTTP/2 and their answers back, without looking into them (the
//! kernel encodes and decodes the messages).
//!
//! `cache-proxy <kernel address> <remote address> <batch descriptor> <answer descriptor>`.
//!
//! The batches and answers: `kernel.rs`, shared with the proxy that
//! answers calls from a bucket itself (`bin/cache-gcs.rs`).

mod kernel;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::{Buf, BufMut, Bytes, BytesMut};
use h2::client::SendRequest;
use tokio::net::TcpStream;

use kernel::{INTERNAL, UNAVAILABLE};

/// How many calls are made at once. bazel-remote takes memory for each it
/// answers (a record written: about 0.8 MB) and keeps it for minutes: the
/// 3,289 records of a map's runs, written in one batch, took 2.5 GB of the
/// host's.
const AT_ONCE: usize = 128;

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

async fn run(kernel: SocketAddr, remote: SocketAddr, fd: i32, answers: std::fs::File) -> Result<(), String> {
    let k = kernel::connect(kernel).await?;
    let grpc = Grpc::new(remote);
    kernel::serve(k, fd, answers, AT_ONCE, move |c| {
        let g = grpc.clone();
        async move {
            let reply = g.call(&c.path, c.body).await;
            if c.unzstd == 0 || reply.0 != 0 {
                return reply;
            }
            match unzstd(&reply.1, c.unzstd) {
                Ok(m) => (0, vec![m]),
                Err(e) => {
                    eprintln!("cache-proxy: {}: {e}", c.path);
                    (INTERNAL, Vec::new())
                }
            }
        }
    })
    .await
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
