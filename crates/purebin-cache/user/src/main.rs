//! The action cache's proxy (`purebin_cache::open`): the kernel's REAPI
//! calls, answered on the route xtask gave the kernel.
//!
//! `cache-proxy <kernel address> <batch descriptor> <answer descriptor>`,
//! then the route:
//! - `grpc <remote address>`: it carries them to bazel-remote on the host
//!   (`grpc.rs`);
//! - `gcs <bucket> <token address>`: it answers them itself from a Google
//!   Cloud Storage bucket (`gcs.rs`).
//!
//! The batches and answers: `kernel.rs`. Before its first batch, the
//! kernel says where the hosts the proxy may reach are (programs have no
//! DNS): `u64` length, then a line per host, its name and the addresses
//! it resolved to, separated by spaces.
//!
//! On either route the proxy also fetches files the kernel can't have any
//! other way ([`FETCH`]): the downloads' own program's, which the kernel
//! then checks and caches. It fetches from those hosts only, over HTTPS,
//! and is trusted with nothing: the kernel checks what it fetched.

extern crate alloc;

mod casblob;
mod gcs;
mod grpc;
mod kernel;
#[path = "../../src/msg.rs"]
mod msg;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use kernel::{Call, Reply, UNAVAILABLE, frames};
use object_store::client::{HttpError, HttpRequest, HttpResponse, HttpService};
use tokio::io::AsyncReadExt;

/// A file fetched (`/purebin.Fetch/Get`): its request message is the
/// URL, `https://<host>/...` with a host the kernel named; its response
/// message the file. NOT_FOUND if the host said 404.
const FETCH: &str = "/purebin.Fetch/Get";
/// gRPC statuses.
const INVALID_ARGUMENT: u32 = 3;
const NOT_FOUND: u32 = 5;
/// HTTP/2 connections to the hosts: a request to a bucket takes about
/// 100 ms, and a connection carries about 100 at once.
const CONNECTIONS: usize = 8;
/// Waits before each try of a fetch after the first, when one failed
/// without an answer or with a server's error.
const FETCH_RETRY_MS: [u64; 3] = [500, 2000, 5000];

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let parsed = match words.as_slice() {
        [_, kernel, fd, answers, route @ ..] => (|| {
            let route = match route {
                ["grpc", remote] => Route::Grpc(remote.parse().ok()?),
                ["gcs", bucket, tokens] => Route::Gcs(bucket.to_string(), tokens.parse().ok()?),
                _ => return None,
            };
            Some((
                kernel.parse().ok()?,
                fd.parse().ok()?,
                answers.parse::<i32>().ok()?,
                route,
            ))
        })(),
        _ => None,
    };
    let Some((kernel, fd, answers, route)) = parsed else {
        eprintln!(
            "usage: cache-proxy <kernel address> <batch descriptor> <answer descriptor> \
             (grpc <remote address> | gcs <bucket> <token address>)"
        );
        std::process::exit(2);
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .expect("cache-proxy: a runtime");
    // SAFETY: the kernel opened this descriptor for us; nothing else uses it.
    let answers = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(answers) };
    if let Err(e) = rt.block_on(run(kernel, route, fd, answers)) {
        eprintln!("cache-proxy: {e}");
        std::process::exit(1);
    }
}

enum Route {
    /// bazel-remote's gRPC port.
    Grpc(SocketAddr),
    /// A bucket, and xtask's tokens for it.
    Gcs(String, SocketAddr),
}

async fn run(
    kernel: SocketAddr,
    route: Route,
    fd: i32,
    answers: std::fs::File,
) -> Result<(), String> {
    let mut k = kernel::connect(kernel).await?;
    let len = k
        .read_u64()
        .await
        .map_err(|e| format!("reading from the kernel: {e}"))?;
    let mut text = vec![0; len as usize];
    k.read_exact(&mut text)
        .await
        .map_err(|e| format!("reading from the kernel: {e}"))?;
    let hosts = hosts(&String::from_utf8_lossy(&text));
    let clients = Clients::new(&hosts)?;
    let fetch = Arc::new(Fetch {
        hosts: hosts.into_iter().map(|(h, _)| h).collect(),
        clients: clients.clone(),
    });
    match route {
        Route::Grpc(remote) => {
            let g = grpc::Grpc::new(remote);
            kernel::serve(k, fd, answers, grpc::AT_ONCE, move |c| {
                let (g, fetch) = (g.clone(), fetch.clone());
                async move {
                    match c.path.as_str() {
                        FETCH => fetch.call(c).await,
                        _ => grpc::call(g, c).await,
                    }
                }
            })
            .await
        }
        Route::Gcs(bucket, tokens) => {
            if !fetch.hosts.iter().any(|h| h == gcs::HOST) {
                return Err(format!("{} didn't resolve", gcs::HOST));
            }
            let g = Arc::new(gcs::Gcs::new(&bucket, clients, tokens)?);
            kernel::serve(k, fd, answers, gcs::AT_ONCE, move |c| {
                let (g, fetch) = (g.clone(), fetch.clone());
                async move {
                    match c.path.as_str() {
                        FETCH => fetch.call(c).await,
                        _ => g.call(c).await,
                    }
                }
            })
            .await
        }
    }
}

/// The hosts in the kernel's hello, each with its addresses (port 443).
fn hosts(text: &str) -> Vec<(String, Vec<SocketAddr>)> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let host = words.next()?.to_string();
            let addrs: Vec<SocketAddr> = words
                .filter_map(|a| a.parse::<IpAddr>().ok())
                .map(|ip| SocketAddr::new(ip, 443))
                .collect();
            (!addrs.is_empty()).then_some((host, addrs))
        })
        .collect()
}

/// [`CONNECTIONS`] HTTPS clients, each its own connection, taking requests
/// in turn. They know where the kernel's hosts are and trust the CAs
/// compiled in (the proxy has no files).
#[derive(Debug, Clone)]
pub struct Clients(Arc<[reqwest::Client]>, Arc<AtomicUsize>);

impl Clients {
    fn new(hosts: &[(String, Vec<SocketAddr>)]) -> Result<Clients, String> {
        // ring's provider, deprecated for aws-lc-rs's, which needs cmake and
        // more of a C toolchain for the target than ring's clang.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("TLS: {e}"))?
            .with_root_certificates(rustls::RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            })
            .with_no_client_auth();
        tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let clients = (0..CONNECTIONS)
            .map(|_| {
                let mut b = reqwest::Client::builder()
                    .use_preconfigured_tls(tls.clone())
                    .connect_timeout(Duration::from_secs(10))
                    .timeout(Duration::from_secs(300));
                for (host, addrs) in hosts {
                    b = b.resolve_to_addrs(host, addrs);
                }
                b.build().map_err(|e| format!("an HTTP client: {e}"))
            })
            .collect::<Result<Arc<[_]>, _>>()?;
        Ok(Clients(clients, Arc::default()))
    }

    fn next(&self) -> &reqwest::Client {
        &self.0[self.1.fetch_add(1, Ordering::Relaxed) % self.0.len()]
    }
}

#[async_trait::async_trait]
impl HttpService for Clients {
    async fn call(&self, req: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.next().call(req).await
    }
}

/// Files fetched for the kernel ([`FETCH`]).
struct Fetch {
    /// The hosts it may fetch from: those the kernel named.
    hosts: Vec<String>,
    clients: Clients,
}

impl Fetch {
    async fn call(&self, c: Call) -> Reply {
        let url = match frames(c.body)
            .first()
            .map(|u| String::from_utf8(u.to_vec()))
        {
            Some(Ok(url)) => url,
            _ => return (INVALID_ARGUMENT, Vec::new()),
        };
        let host = url
            .strip_prefix("https://")
            .and_then(|r| r.split(['/', ':']).next());
        if !host.is_some_and(|h| self.hosts.iter().any(|k| k == h)) {
            eprintln!("cache-proxy: {url}: not a host the kernel named");
            return (INVALID_ARGUMENT, Vec::new());
        }
        let mut waits = FETCH_RETRY_MS.iter();
        loop {
            let why = match self.clients.next().get(&url).send().await {
                Ok(r) if r.status().is_success() => match r.bytes().await {
                    Ok(b) => return (0, vec![b]),
                    Err(e) => e.to_string(),
                },
                Ok(r) if r.status() == reqwest::StatusCode::NOT_FOUND => {
                    return (NOT_FOUND, Vec::new());
                }
                Ok(r) if r.status().is_client_error() => {
                    eprintln!("cache-proxy: {url}: {}", r.status());
                    return (UNAVAILABLE, Vec::new());
                }
                Ok(r) => r.status().to_string(),
                Err(e) => e.to_string(),
            };
            let Some(&ms) = waits.next() else {
                eprintln!(
                    "cache-proxy: {url}: {why}; failed {} times",
                    FETCH_RETRY_MS.len() + 1
                );
                return (UNAVAILABLE, Vec::new());
            };
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
    }
}
