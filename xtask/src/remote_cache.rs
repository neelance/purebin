//! The action cache of kernels that use one (`purebin_cache::host_cache!`):
//! bazel-remote (Homebrew), started once per xtask invocation on free
//! ports on 127.0.0.1, its directory `target/purebin-cache/bazel-remote`.
//! A kernel whose cache has a Google Cloud Storage bucket behind it
//! (`host_cache!(gcs: "bucket")`) gets a bazel-remote of its own for that
//! bucket, its directory `bazel-remote-gcs-<bucket>`: it looks up there
//! what it doesn't have and uploads what it stores, with the Mac's
//! Application Default Credentials. Its own directory, so what the
//! other kernels store (tests' records) isn't uploaded.
//! The kernel reaches it through gvproxy at `10.0.2.100` (the Mac's
//! 127.0.0.1) and the gRPC port, which xtask gives it in fw_cfg
//! (`opt/purebin/remote-cache`). Stopped when xtask ends.
//!
//! What xtask puts in the cache before boot (the fetcher's store paths,
//! [`crate::nix_prefetch`]) goes there too, over its HTTP API: blobs as
//! they are, records as action results whose `stdout_raw` holds them, as
//! the kernel's proxy stores them.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use std::{fs, thread};

use crate::stop;

/// The running bazel-remote: its gRPC and HTTP ports.
pub(crate) struct Remote {
    pub grpc: u16,
    http: u16,
}

/// The remote caches started, by bucket.
type Started = BTreeMap<Option<String>, Result<&'static Remote, String>>;
static REMOTES: Mutex<Started> = Mutex::new(BTreeMap::new());
static CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());

/// The remote cache with `bucket` behind it (none: the Mac's alone),
/// started on first use.
pub(crate) fn get(cache_dir: &Path, bucket: Option<&str>) -> Result<&'static Remote, String> {
    let mut started = REMOTES.lock().unwrap();
    started
        .entry(bucket.map(String::from))
        .or_insert_with(|| start(cache_dir, bucket).map(|r| &*Box::leak(Box::new(r))))
        .clone()
}

fn free_port() -> Result<u16, String> {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| format!("a free port: {e}"))
}

fn start(cache_dir: &Path, bucket: Option<&str>) -> Result<Remote, String> {
    let (grpc, http) = (free_port()?, free_port()?);
    let name = bucket.map_or_else(
        || "bazel-remote".to_string(),
        |b| format!("bazel-remote-gcs-{b}"),
    );
    let dir = cache_dir.join(&name);
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let log_path = cache_dir.join(format!("{name}.log"));
    let log = File::create(&log_path).map_err(|e| format!("{}: {e}", log_path.display()))?;
    let mut cmd = Command::new("bazel-remote");
    cmd.arg("--dir")
        .arg(&dir)
        .args(["--max_size", "20", "--access_log_level", "none"])
        .arg(format!("--grpc_address=127.0.0.1:{grpc}"))
        .arg(format!("--http_address=127.0.0.1:{http}"));
    if let Some(b) = bucket {
        cmd.arg(format!("--gcs_proxy.bucket={b}"))
            .arg("--gcs_proxy.use_default_credentials");
    }
    let child = cmd
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .spawn()
        .map_err(|e| format!("could not start bazel-remote (brew install bazel-remote): {e}"))?;
    stop::child(child.id());
    CHILDREN.lock().unwrap().push(child);
    let deadline = Instant::now() + Duration::from_secs(20);
    while TcpStream::connect(("127.0.0.1", grpc)).is_err()
        || TcpStream::connect(("127.0.0.1", http)).is_err()
    {
        if Instant::now() > deadline {
            return Err(format!(
                "bazel-remote didn't listen within 20 s (see {})",
                log_path.display()
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }
    let behind = bucket.map_or_else(String::new, |b| format!(", gs://{b} behind it"));
    eprintln!("[xtask] remote cache: bazel-remote, gRPC on 127.0.0.1:{grpc}{behind}");
    Ok(Remote { grpc, http })
}

/// Stops the bazel-remotes started.
pub(crate) fn stop() {
    for mut c in CHILDREN.lock().unwrap().drain(..) {
        let _ = c.kill();
        let _ = c.wait();
        stop::forget_child(c.id());
    }
}

impl Remote {
    /// Makes one HTTP request and returns the response's status.
    fn request(&self, method: &str, path: &str, body: &[u8]) -> Result<u16, String> {
        let mut s = TcpStream::connect(("127.0.0.1", self.http))
            .map_err(|e| format!("bazel-remote: {e}"))?;
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes())
            .and_then(|_| s.write_all(body))
            .map_err(|e| format!("bazel-remote: {e}"))?;
        let mut resp = Vec::new();
        let _ = s.read_to_end(&mut resp);
        let line = String::from_utf8_lossy(
            &resp[..resp.iter().position(|&b| b == b'\r').unwrap_or(resp.len())],
        )
        .into_owned();
        line.split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .ok_or_else(|| format!("bazel-remote: {method} {path}: {line:?}"))
    }

    /// True if entry `path` (`cas/<hash>`, `ac/<key>`) is there.
    pub(crate) fn has(&self, path: &str) -> Result<bool, String> {
        Ok(self.request("HEAD", &format!("/{path}"), &[])? == 200)
    }

    /// Puts entry `path` with `data`, unless it's there.
    pub(crate) fn put(&self, path: &str, data: &[u8]) -> Result<(), String> {
        if self.has(path)? {
            return Ok(());
        }
        let body = if path.starts_with("ac/") {
            action_result(data)
        } else {
            data.to_vec()
        };
        match self.request("PUT", &format!("/{path}"), &body)? {
            200..=299 => Ok(()),
            code => Err(format!("bazel-remote: PUT /{path}: status {code}")),
        }
    }
}

/// An `ActionResult` whose `stdout_raw` (field 5) is `data`.
fn action_result(data: &[u8]) -> Vec<u8> {
    let mut out = vec![5 << 3 | 2];
    let mut n = data.len() as u64;
    loop {
        let b = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
    out.extend_from_slice(data);
    out
}
