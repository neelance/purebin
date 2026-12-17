//! The action cache of kernels that use one (`purebin_cache::host_cache!`),
//! and how the kernel reaches it ([`Route`]).
//!
//! On the host: bazel-remote (Homebrew; on Linux, its release binary on
//! the `PATH`), started once per xtask invocation on free
//! ports on 127.0.0.1, its directory `target/purebin-cache/bazel-remote`.
//! A kernel whose cache has a Google Cloud Storage bucket behind it
//! (`host_cache!(gcs: "bucket")`) gets a bazel-remote of its own for that
//! bucket, its directory `bazel-remote-gcs-<bucket>`: it looks up there
//! what it doesn't have and uploads what it stores, with the host's
//! Application Default Credentials. Its own directory, so what the
//! other kernels store (tests' records) isn't uploaded.
//!
//! bazel-remote uploads after it has stored, from a queue in memory that
//! nothing drains when it stops: what's queued then is lost, while the
//! local directory has it, so nothing ever uploads it. Each queued upload
//! holds its file open, so xtask counts the files it has open in its
//! directory ([`pending`]) and stops it only once there are none. A
//! signal that ends xtask (Ctrl-C, a closed terminal, a kill of its
//! process tree) doesn't reach it: it's started detached, in a process
//! group of its own, and goes on uploading, then exits after [`IDLE`]
//! without requests. While xtask runs it asks for a blob every minute so
//! that doesn't happen. Its process id is in
//! `bazel-remote-gcs-<bucket>.pid`: the next xtask waits for an earlier
//! one's uploads and stops it before starting its own on the directory.
//!
//! The kernel reaches it through gvproxy at `10.0.2.100` (the host's
//! 127.0.0.1) and the gRPC port, which xtask gives it in fw_cfg
//! (`opt/purebin/remote-cache`). Stopped when xtask ends (one with a
//! bucket behind it once its uploads are done, above).
//!
//! In the bucket alone (`--bucket-only`, for a machine whose disk is gone
//! after the run, such as CI's): nothing on the host but access tokens.
//! The kernel's proxy reads and writes the bucket itself, in
//! bazel-remote's layout there, and a write is done once the bucket has
//! it. xtask hands out access tokens (`GOOGLE_OAUTH_ACCESS_TOKEN`, else
//! from gcloud: [`access_token`]), one per connection to a port on
//! 127.0.0.1, which the kernel reaches as above (`opt/purebin/gcs-tokens`).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use std::{fs, io, thread};

use crate::stop;

// The proxy's, tested on the host here.
#[cfg(test)]
#[path = "../../crates/purebin-cache/user/src/casblob.rs"]
mod casblob;

/// Where a kernel's action cache is.
#[derive(Clone, Copy)]
pub(crate) enum Route {
    /// bazel-remote on the host, maybe with a bucket behind it.
    Host(&'static Remote),
    /// The bucket alone (`--bucket-only`).
    Bucket(&'static Bucket),
}

/// The route to the cache with `bucket` behind it (none: the host's
/// alone): the bucket alone with `bucket_only`.
pub(crate) fn route(
    cache_dir: &Path,
    bucket: Option<&str>,
    bucket_only: bool,
) -> Result<Route, String> {
    match (bucket, bucket_only) {
        (Some(_), true) => Ok(Route::Bucket(Bucket::get()?)),
        (None, true) => {
            Err("--bucket-only: the kernel's cache has no bucket (`host_cache!(gcs: ..)`)".into())
        }
        (b, false) => Ok(Route::Host(get(cache_dir, b)?)),
    }
}

impl Route {
    /// The fw_cfg file that tells the kernel the route, and the port in it.
    pub(crate) fn fw_cfg(self) -> (&'static str, u16) {
        match self {
            Route::Host(r) => ("opt/purebin/remote-cache", r.grpc),
            Route::Bucket(b) => ("opt/purebin/gcs-tokens", b.tokens),
        }
    }
}

/// The running bazel-remote: its gRPC and HTTP ports.
pub(crate) struct Remote {
    grpc: u16,
    http: u16,
}

/// The remote caches started, by bucket.
type Started = BTreeMap<Option<String>, Result<&'static Remote, String>>;
static REMOTES: Mutex<Started> = Mutex::new(BTreeMap::new());
static CHILDREN: Mutex<Vec<Running>> = Mutex::new(Vec::new());

/// A bazel-remote xtask started: its child process, or with a bucket
/// behind it (not xtask's child) its process id, directory and process
/// id file.
enum Running {
    Child(Child),
    Detached(u32, PathBuf, PathBuf),
}

/// How long a bazel-remote with a bucket behind it stays without
/// requests, once xtask is gone: time to finish its uploads.
const IDLE: &str = "15m";
/// The longest xtask waits for a bazel-remote's uploads.
const UPLOADS_MAX: Duration = Duration::from_secs(600);

/// The remote cache with `bucket` behind it (none: the host's alone),
/// started on first use.
pub(crate) fn get(cache_dir: &Path, bucket: Option<&str>) -> Result<&'static Remote, String> {
    let mut started = REMOTES.lock().unwrap();
    started
        .entry(bucket.map(String::from))
        .or_insert_with(|| start(cache_dir, bucket).map(|r| &*Box::leak(Box::new(r))))
        .clone()
}

/// Two free ports, both held until both are known: the host may give a
/// port just let go of again.
fn free_ports() -> Result<(u16, u16), String> {
    let held = || TcpListener::bind("127.0.0.1:0");
    let ports = || {
        let (a, b) = (held()?, held()?);
        Ok((a.local_addr()?.port(), b.local_addr()?.port()))
    };
    ports().map_err(|e: io::Error| format!("a free port: {e}"))
}

fn start(cache_dir: &Path, bucket: Option<&str>) -> Result<Remote, String> {
    let (grpc, http) = free_ports()?;
    let name = bucket.map_or_else(
        || "bazel-remote".to_string(),
        |b| format!("bazel-remote-gcs-{b}"),
    );
    let dir = cache_dir.join(&name);
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let pid_file = cache_dir.join(format!("{name}.pid"));
    if bucket.is_some() {
        stop_earlier(&pid_file, &dir);
    }
    let log_path = cache_dir.join(format!("{name}.log"));
    let log = File::create(&log_path).map_err(|e| format!("{}: {e}", log_path.display()))?;
    let mut cmd = if bucket.is_some() {
        // Through a shell that exits at once, so it's not in xtask's tree
        // of processes, and in a process group of its own: what stops
        // xtask doesn't reach it.
        let mut sh = Command::new("sh");
        sh.args([
            "-c",
            "\"$0\" \"$@\" </dev/null >>\"$LOG\" 2>&1 & echo $!",
            "bazel-remote",
        ])
        .env("LOG", &log_path)
        .process_group(0);
        sh
    } else {
        Command::new("bazel-remote")
    };
    cmd.arg("--dir")
        .arg(&dir)
        .args(["--max_size", "20", "--access_log_level", "none"])
        .arg(format!("--grpc_address=127.0.0.1:{grpc}"))
        .arg(format!("--http_address=127.0.0.1:{http}"));
    if let Some(b) = bucket {
        cmd.arg(format!("--gcs_proxy.bucket={b}"))
            .arg("--gcs_proxy.use_default_credentials")
            .arg(format!("--idle_timeout={IDLE}"));
    }
    let not_started = |e: String| {
        format!(
            "could not start bazel-remote (brew install bazel-remote; on Linux, its release binary on the PATH: github.com/buchgr/bazel-remote/releases): {e}"
        )
    };
    let running = if bucket.is_some() {
        let out = cmd
            .stdin(Stdio::null())
            .output()
            .map_err(|e| not_started(e.to_string()))?;
        let pid = String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<u32>()
            .map_err(|_| not_started(String::from("no process id")))?;
        fs::write(&pid_file, pid.to_string())
            .map_err(|e| format!("{}: {e}", pid_file.display()))?;
        Running::Detached(pid, dir.clone(), pid_file)
    } else {
        let child = cmd
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log)
            .spawn()
            .map_err(|e| not_started(e.to_string()))?;
        stop::child(child.id());
        Running::Child(child)
    };
    CHILDREN.lock().unwrap().push(running);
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
    if bucket.is_some() {
        // A request a minute, so its idle timeout runs only once xtask
        // is gone.
        thread::spawn(move || {
            let r = Remote { grpc, http };
            loop {
                thread::sleep(Duration::from_secs(60));
                let _ = r.has(&format!("cas/{}", "0".repeat(64)));
            }
        });
    }
    Ok(Remote { grpc, http })
}

/// Stops the bazel-remotes started, each with a bucket behind it once
/// its uploads are done.
pub(crate) fn stop() {
    for r in CHILDREN.lock().unwrap().drain(..) {
        match r {
            Running::Child(mut c) => {
                let _ = c.kill();
                let _ = c.wait();
                stop::forget_child(c.id());
            }
            Running::Detached(pid, dir, pid_file) => {
                wait_for_uploads(pid, &dir);
                terminate(pid);
                let _ = fs::remove_file(pid_file);
            }
        }
    }
}

/// Stops the bazel-remote an earlier xtask left on `dir` (named by
/// `pid_file`), once its uploads are done.
fn stop_earlier(pid_file: &Path, dir: &Path) {
    let Some(pid) = fs::read_to_string(pid_file)
        .ok()
        .and_then(|t| t.trim().parse::<u32>().ok())
    else {
        return;
    };
    if !running(pid) {
        return;
    }
    eprintln!(
        "[xtask] an earlier bazel-remote is on {}: stopping it",
        dir.display()
    );
    wait_for_uploads(pid, dir);
    terminate(pid);
}

/// True if process `pid` is a running bazel-remote: its name and state in
/// `/proc/<pid>/stat` on Linux (an exited one nobody reaped yet is still
/// there, in state Z), from `ps` elsewhere.
fn running(pid: u32) -> bool {
    if cfg!(target_os = "linux") {
        // `<pid> (<name>) <state> ...`
        return fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.split_once(" (")
                .and_then(|(_, rest)| rest.rsplit_once(") "))
                .is_some_and(|(name, rest)| name == "bazel-remote" && !rest.starts_with('Z'))
        });
    }
    Command::new("ps")
        .args(["-o", "comm=", "-p", &pid.to_string()])
        .output()
        .is_ok_and(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .ends_with("bazel-remote")
        })
}

/// Stops bazel-remote `pid` (SIGTERM) and waits up to 10 s for it to go.
fn terminate(pid: u32) {
    let _ = Command::new("kill").arg(pid.to_string()).status();
    let deadline = Instant::now() + Duration::from_secs(10);
    while running(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
}

/// Waits until bazel-remote `pid` has no upload queued (at most
/// [`UPLOADS_MAX`]), saying how many there are while it waits.
fn wait_for_uploads(pid: u32, dir: &Path) {
    let start = Instant::now();
    let mut told: Option<Instant> = None;
    while let Some(n) = pending(pid, dir).filter(|&n| n > 0) {
        if start.elapsed() > UPLOADS_MAX {
            eprintln!("[xtask] bazel-remote: gave up waiting for {n} uploads");
            return;
        }
        if told.is_none_or(|t| t.elapsed() >= Duration::from_secs(5)) {
            eprintln!("[xtask] bazel-remote: {n} uploads to the bucket pending");
            told = Some(Instant::now());
        }
        thread::sleep(Duration::from_millis(250));
    }
}

/// How many files under `dir` bazel-remote `pid` has open: its queued
/// uploads (each holds its file until sent), and reads under way. From
/// `/proc/<pid>/fd` on Linux, lsof elsewhere; None if neither can tell.
fn pending(pid: u32, dir: &Path) -> Option<usize> {
    let dir = fs::canonicalize(dir).ok()?;
    if cfg!(target_os = "linux") {
        let fds = fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
        return Some(
            fds.flatten()
                .filter_map(|fd| fs::read_link(fd.path()).ok())
                .filter(|target| target.starts_with(&dir) && *target != dir)
                .count(),
        );
    }
    let dir = format!("{}/", dir.display());
    let out = Command::new("lsof")
        .args(["-n", "-P", "-Fn", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let listing = String::from_utf8_lossy(&out.stdout);
    Some(
        listing
            .lines()
            .filter(|l| l.strip_prefix('n').is_some_and(|p| p.starts_with(&dir)))
            .count(),
    )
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
    fn has(&self, path: &str) -> Result<bool, String> {
        Ok(self.request("HEAD", &format!("/{path}"), &[])? == 200)
    }
}

/// A bucket the kernel's proxy reads and writes itself, and the port of
/// xtask's access tokens for it.
pub(crate) struct Bucket {
    tokens: u16,
}

/// How long xtask hands out a token from gcloud before asking again: a
/// new one lasts an hour, one gcloud kept still minutes.
const TOKEN_KEPT: Duration = Duration::from_secs(120);

impl Bucket {
    /// xtask's tokens, served from the first use.
    fn get() -> Result<&'static Bucket, String> {
        static TOKENS: Mutex<Option<u16>> = Mutex::new(None);
        let mut tokens = TOKENS.lock().unwrap();
        let port = match *tokens {
            Some(p) => p,
            None => {
                // A token now, so that missing credentials stop the run
                // before boot.
                access_token()?;
                let l =
                    TcpListener::bind("127.0.0.1:0").map_err(|e| format!("a free port: {e}"))?;
                let p = l.local_addr().map_err(|e| e.to_string())?.port();
                thread::spawn(move || serve_tokens(l));
                *tokens = Some(p);
                p
            }
        };
        Ok(Box::leak(Box::new(Bucket { tokens: port })))
    }
}

/// Fetches an access token now, in a thread, for the boot to find kept
/// ([`access_token`]): gcloud takes seconds, which the kernel's build
/// hides.
pub(crate) fn token_ahead() {
    thread::spawn(|| {
        let _ = access_token();
    });
}

/// Answers each connection with an access token, or nothing if gcloud
/// gave none (logged).
fn serve_tokens(l: TcpListener) {
    for conn in l.incoming() {
        let Ok(mut conn) = conn else { continue };
        match access_token() {
            Ok(t) => {
                let _ = conn.write_all(t.as_bytes());
            }
            Err(e) => eprintln!("[xtask] no access token for the kernel's cache: {e}"),
        }
    }
}

/// An access token for Google Cloud Storage: `GOOGLE_OAUTH_ACCESS_TOKEN`
/// if set (as Terraform's Google provider reads it; CI's auth action
/// mints one, valid for the job), handed out as it is. Else from gcloud:
/// the Application Default Credentials (what bazel-remote uses), else
/// gcloud's own account, kept for [`TOKEN_KEPT`].
fn access_token() -> Result<String, String> {
    if let Ok(t) = std::env::var("GOOGLE_OAUTH_ACCESS_TOKEN")
        && !t.trim().is_empty()
    {
        return Ok(t.trim().to_string());
    }
    static KEPT: Mutex<Option<(Instant, String)>> = Mutex::new(None);
    let mut kept = KEPT.lock().unwrap();
    if let Some((at, t)) = kept.as_ref()
        && at.elapsed() < TOKEN_KEPT
    {
        return Ok(t.clone());
    }
    let mut errors = Vec::new();
    for args in [
        &["auth", "application-default", "print-access-token"][..],
        &["auth", "print-access-token"],
    ] {
        match Command::new("gcloud").args(args).output() {
            Ok(out) if out.status.success() && !out.stdout.trim_ascii().is_empty() => {
                let t = String::from_utf8_lossy(out.stdout.trim_ascii()).into_owned();
                *kept = Some((Instant::now(), t.clone()));
                return Ok(t);
            }
            Ok(out) => errors.push(format!(
                "gcloud {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            )),
            Err(e) => errors.push(format!("gcloud: {e}")),
        }
    }
    Err(errors.join("; "))
}
