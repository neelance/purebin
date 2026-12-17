//! The kernel's end of the proxy (`purebin-cache`'s `remote.rs`): batches
//! of calls in, answers out, whatever the route.
//!
//! The kernel says a batch is ready on the connection (`u64` length);
//! the batch is the file open at the batch descriptor, mapped (not
//! copied): `u32` count, then per call `u16` path length and path, `u64`
//! the size of the blob if it's a zstd-compressed ByteStream read (else 0:
//! its answer is decompressed here, to one `ReadResponse`), `u64` body
//! length and body (gRPC-framed request messages). The calls of a batch
//! are made in order, up to `at_once` at once; each answer, as it comes,
//! is written to the file open at the answer descriptor, with one `write`:
//! `u32` the call's index, `u32` gRPC status, `u32` count of response
//! messages, each `u64` length and the message (unframed); then the
//! connection says so (`u64` its length).

use std::fs::File;
use std::future::Future;
use std::net::SocketAddr;

use bytes::{Buf, BufMut, Bytes, BytesMut};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// gRPC statuses the proxies give themselves.
pub const INTERNAL: u32 = 13;
pub const UNAVAILABLE: u32 = 14;

/// A line per batch on stderr, with times (the kernel's clock).
const TIMELINE: bool = false;

/// A call of a batch.
pub struct Call {
    /// The gRPC method's path.
    pub path: String,
    /// For a compressed ByteStream read, the blob's size; else 0.
    pub unzstd: u64,
    /// The request messages, gRPC-framed: slices of the mapped batch.
    pub body: Bytes,
}

/// A call's answer: its gRPC status and response messages.
pub type Reply = (u32, Vec<Bytes>);

/// The connection to the kernel at `addr`.
pub async fn connect(addr: SocketAddr) -> Result<TcpStream, String> {
    let k = TcpStream::connect(addr)
        .await
        .map_err(|e| format!("connecting to the kernel at {addr}: {e}"))?;
    k.set_nodelay(true).ok();
    Ok(k)
}

/// Answers the kernel's batches on `k` until it closes the connection:
/// each call by `call`, up to `at_once` at once.
pub async fn serve<F, Fut>(
    mut k: TcpStream,
    fd: i32,
    mut answers: File,
    at_once: usize,
    call: F,
) -> Result<(), String>
where
    F: Fn(Call) -> Fut,
    Fut: Future<Output = Reply> + Send + 'static,
{
    loop {
        let len = match k.read_u64().await {
            Ok(n) => n as usize,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(format!("reading from the kernel: {e}")),
        };
        let t0 = now_ms();
        let calls = parse(map(fd, len)?).ok_or("a malformed batch from the kernel")?;
        let n = calls.len();
        let mut waiting = calls.into_iter().enumerate().map(|(i, c)| {
            let path = c.path.clone();
            let reply = call(c);
            async move {
                let t = now_ms();
                (i, reply.await, path, now_ms() - t)
            }
        });
        let mut tasks: tokio::task::JoinSet<_> = waiting.by_ref().take(at_once).collect();
        let (mut answered, mut first, mut slowest) = (0, None, (String::new(), 0.0));
        while let Some(done) = tasks.join_next().await {
            let (i, (status, messages), path, took) = done.map_err(|e| format!("a call: {e}"))?;
            if let Some(next) = waiting.next() {
                tasks.spawn(next);
            }
            let mut out = BytesMut::new();
            out.put_u32(i as u32);
            out.put_u32(status);
            out.put_u32(messages.len() as u32);
            for m in messages {
                out.put_u64(m.len() as u64);
                out.put_slice(&m);
            }
            // A file in the kernel: the write is a copy, it never waits.
            std::io::Write::write_all(&mut answers, &out)
                .map_err(|e| format!("answering the kernel: {e}"))?;
            k.write_u64(out.len() as u64)
                .await
                .map_err(|e| format!("answering the kernel: {e}"))?;
            answered += out.len();
            first.get_or_insert(now_ms());
            if took > slowest.1 {
                slowest = (path, took);
            }
        }
        if TIMELINE {
            let first = first.unwrap_or(t0);
            eprintln!(
                "proxy: batch at {t0:.1} ms: {n} calls, {} KiB; first answered at \
                 {first:.1} ms, last at {:.1} ms (slowest {} {:.1} ms); {} KiB answered",
                len >> 10,
                now_ms(),
                slowest.0,
                slowest.1,
                answered >> 10
            );
        }
    }
}

/// Milliseconds on the monotonic clock (the kernel's uptime).
fn now_ms() -> f64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a plain clock read into a local.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as f64 * 1e3 + t.tv_nsec as f64 / 1e6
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
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            fd,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return Err(format!(
            "mapping the batch: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(Bytes::from_owner(Map(p as *const u8, len)))
}

/// A batch's calls (their bodies slices of the mapping).
fn parse(mut b: Bytes) -> Option<Vec<Call>> {
    let take = |b: &mut Bytes, n: usize| {
        if b.remaining() >= n {
            Some(b.split_to(n))
        } else {
            None
        }
    };
    let n = take(&mut b, 4)?.get_u32();
    let mut calls = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let plen = take(&mut b, 2)?.get_u16() as usize;
        let path = String::from_utf8(take(&mut b, plen)?.to_vec()).ok()?;
        let unzstd = take(&mut b, 8)?.get_u64();
        let blen = take(&mut b, 8)?.get_u64() as usize;
        calls.push(Call {
            path,
            unzstd,
            body: take(&mut b, blen)?,
        });
    }
    Some(calls)
}

/// The request messages in a gRPC-framed body.
pub fn frames(mut body: Bytes) -> Vec<Bytes> {
    let mut out = Vec::new();
    while body.len() >= 5 {
        let len = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
        if body[0] != 0 || body.len() < 5 + len {
            break;
        }
        body.advance(5);
        out.push(body.split_to(len));
    }
    out
}
