//! The action cache's proxy that is its remote cache itself: it answers
//! the kernel's REAPI calls from a Google Cloud Storage bucket, with
//! `object_store`, in the layout bazel-remote keeps there (`ac/<key>`: the
//! `ActionResult` as it was written; `cas.v2/<sha256>`: `casblob.rs`). So
//! kernels with bazel-remote and that bucket behind it share its entries.
//! A write is answered once the bucket has it: when the kernel has its
//! answers, what it wrote is there, and nothing waits on a queue.
//!
//! `cache-gcs <kernel address> <bucket> <token address> <batch descriptor> <answer descriptor>`.
//!
//! The batches and answers: `kernel.rs`. Before its first batch, the
//! kernel says where storage.googleapis.com is (`u64` length, then the
//! addresses it resolved, separated by spaces): programs have no DNS. An
//! access token comes from xtask on the host, one per connection to
//! `<token address>`, again every [`TOKEN_EVERY`].
//!
//! Shortcuts:
//! - A blob is read and written whole, never by ranges or in parts.
//! - A record isn't checked for the blobs it names (bazel-remote checks
//!   its stdout's): purebin's records name none it needs to.

extern crate alloc;

#[path = "../casblob.rs"]
mod casblob;
#[path = "../kernel.rs"]
mod kernel;
#[path = "../../../src/msg.rs"]
mod msg;

use std::fmt::Write as _;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::{Buf, Bytes};
use futures_util::future::join_all;
use kernel::{Call, INTERNAL, Reply, UNAVAILABLE};
use object_store::client::{
    HttpClient, HttpConnector, HttpError, HttpRequest, HttpResponse, HttpService,
};
use object_store::gcp::{GcpCredential, GoogleCloudStorage, GoogleCloudStorageBuilder};
use object_store::path::Path;
use object_store::{ClientOptions, CredentialProvider, ObjectStoreExt, PutPayload};
use prost::Message;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::{Semaphore, watch};

/// The bucket's host, reached at the addresses the kernel resolved.
const HOST: &str = "storage.googleapis.com";
/// How many calls are made at once.
const AT_ONCE: usize = 512;
/// How many requests to the bucket are under way at once, over all
/// calls, and over how many HTTP/2 connections: a request takes GCS
/// about 100 ms, and a connection carries about 100 at once.
const REQUESTS: usize = 512;
const CONNECTIONS: usize = 8;
/// How often a new access token is fetched: a token xtask hands out lasts
/// minutes at least.
const TOKEN_EVERY: Duration = Duration::from_secs(120);
/// The longest a request waits for the first token.
const TOKEN_WAIT: Duration = Duration::from_secs(60);

/// gRPC statuses.
const INVALID_ARGUMENT: u32 = 3;
const NOT_FOUND: u32 = 5;
const UNIMPLEMENTED: u32 = 12;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(kernel), Some(bucket), Some(tokens), Some(fd), Some(answers)) = (
        args.get(1).and_then(|a| a.parse().ok()),
        args.get(2).cloned(),
        args.get(3).and_then(|a| a.parse().ok()),
        args.get(4).and_then(|a| a.parse().ok()),
        args.get(5).and_then(|a| a.parse::<i32>().ok()),
    ) else {
        eprintln!(
            "usage: cache-gcs <kernel address> <bucket> <token address> \
             <batch descriptor> <answer descriptor>"
        );
        std::process::exit(2);
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .expect("cache-gcs: a runtime");
    // SAFETY: the kernel opened this descriptor for us; nothing else uses it.
    let answers = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(answers) };
    if let Err(e) = rt.block_on(run(kernel, bucket, tokens, fd, answers)) {
        eprintln!("cache-gcs: {e}");
        std::process::exit(1);
    }
}

async fn run(
    kernel: SocketAddr,
    bucket: String,
    tokens: SocketAddr,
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
    let addrs: Vec<SocketAddr> = String::from_utf8_lossy(&text)
        .split_whitespace()
        .filter_map(|a| a.parse::<IpAddr>().ok())
        .map(|ip| SocketAddr::new(ip, 443))
        .collect();
    if addrs.is_empty() {
        return Err(format!("{HOST} didn't resolve"));
    }
    let gcs = Arc::new(Gcs {
        store: store(&bucket, &addrs, tokens)?,
        requests: Semaphore::new(REQUESTS),
    });
    kernel::serve(k, fd, answers, AT_ONCE, move |c| gcs.clone().call(c)).await
}

/// The bucket, through `object_store` with our HTTP client and tokens.
fn store(
    bucket: &str,
    addrs: &[SocketAddr],
    tokens: SocketAddr,
) -> Result<GoogleCloudStorage, String> {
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
    // A client is a connection: each has its own pool.
    let clients = (0..CONNECTIONS)
        .map(|_| {
            reqwest::Client::builder()
                .use_preconfigured_tls(tls.clone())
                .resolve_to_addrs(HOST, addrs)
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(300))
                .build()
                .map_err(|e| format!("an HTTP client: {e}"))
        })
        .collect::<Result<Arc<[_]>, _>>()?;
    GoogleCloudStorageBuilder::new()
        .with_bucket_name(bucket)
        .with_credentials(Arc::new(Tokens::start(tokens)))
        .with_http_connector(Connector(Clients(clients, Arc::default())))
        .build()
        .map_err(|e| format!("the bucket {bucket}: {e}"))
}

/// Our HTTP client for `object_store`: it knows where [`HOST`] is and
/// trusts the CAs compiled in (the proxy has no files).
#[derive(Debug)]
struct Connector(Clients);

impl HttpConnector for Connector {
    fn connect(&self, _: &ClientOptions) -> object_store::Result<HttpClient> {
        Ok(HttpClient::new(self.0.clone()))
    }
}

/// [`CONNECTIONS`] clients, taking requests in turn.
#[derive(Debug, Clone)]
struct Clients(Arc<[reqwest::Client]>, Arc<AtomicUsize>);

#[async_trait::async_trait]
impl HttpService for Clients {
    async fn call(&self, req: HttpRequest) -> Result<HttpResponse, HttpError> {
        let i = self.1.fetch_add(1, Ordering::Relaxed) % self.0.len();
        self.0[i].call(req).await
    }
}

/// Access tokens from xtask, the latest one.
#[derive(Debug)]
struct Tokens(watch::Receiver<Option<Arc<GcpCredential>>>);

impl Tokens {
    /// Fetches a token from `addr` now and every [`TOKEN_EVERY`], in a task.
    fn start(addr: SocketAddr) -> Tokens {
        let (tx, rx) = watch::channel(None);
        tokio::spawn(async move {
            loop {
                let wait = match fetch_token(addr).await {
                    Ok(bearer) => {
                        let _ = tx.send(Some(Arc::new(GcpCredential { bearer })));
                        TOKEN_EVERY
                    }
                    Err(e) => {
                        eprintln!("cache-gcs: an access token: {e}");
                        Duration::from_secs(5)
                    }
                };
                tokio::time::sleep(wait).await;
            }
        });
        Tokens(rx)
    }
}

async fn fetch_token(addr: SocketAddr) -> Result<String, String> {
    let mut s = TcpStream::connect(addr)
        .await
        .map_err(|e| format!("connecting to xtask at {addr}: {e}"))?;
    let mut token = String::new();
    s.read_to_string(&mut token)
        .await
        .map_err(|e| format!("reading from xtask: {e}"))?;
    let token = token.trim();
    if token.is_empty() {
        return Err("xtask had none (its log says why)".into());
    }
    Ok(token.to_string())
}

#[async_trait::async_trait]
impl CredentialProvider for Tokens {
    type Credential = GcpCredential;

    async fn get_credential(&self) -> object_store::Result<Arc<GcpCredential>> {
        let mut rx = self.0.clone();
        match tokio::time::timeout(TOKEN_WAIT, rx.wait_for(Option::is_some)).await {
            Ok(Ok(t)) => Ok(t.clone().unwrap()),
            _ => Err(object_store::Error::Generic {
                store: "GCS",
                source: "no access token from xtask".into(),
            }),
        }
    }
}

/// The methods answered, as gRPC paths.
const FIND_MISSING: &str =
    "/build.bazel.remote.execution.v2.ContentAddressableStorage/FindMissingBlobs";
const UPDATE_BLOBS: &str =
    "/build.bazel.remote.execution.v2.ContentAddressableStorage/BatchUpdateBlobs";
const READ_BLOBS: &str =
    "/build.bazel.remote.execution.v2.ContentAddressableStorage/BatchReadBlobs";
const GET_RESULT: &str = "/build.bazel.remote.execution.v2.ActionCache/GetActionResult";
const UPDATE_RESULT: &str = "/build.bazel.remote.execution.v2.ActionCache/UpdateActionResult";
const READ: &str = "/google.bytestream.ByteStream/Read";
const WRITE: &str = "/google.bytestream.ByteStream/Write";

/// A failed call: its gRPC status.
type Failed = u32;

struct Gcs {
    store: GoogleCloudStorage,
    requests: Semaphore,
}

impl Gcs {
    async fn call(self: Arc<Self>, c: Call) -> Reply {
        let messages = frames(c.body);
        let Some(first) = messages.first().cloned() else {
            return (INVALID_ARGUMENT, Vec::new());
        };
        let answer = match c.path.as_str() {
            GET_RESULT => self.get_result(first).await,
            UPDATE_RESULT => self.update_result(first).await,
            FIND_MISSING => self.find_missing(first).await,
            READ_BLOBS => self.read_blobs(first).await,
            UPDATE_BLOBS => self.update_blobs(first).await,
            READ => self.read(first).await,
            WRITE => self.write(messages).await,
            _ => Err(UNIMPLEMENTED),
        };
        match answer {
            Ok(m) => (0, vec![m]),
            Err(status) => (status, Vec::new()),
        }
    }

    async fn get_result(&self, req: Bytes) -> Result<Bytes, Failed> {
        let req = decode::<msg::GetActionResultRequest>(req)?;
        let key = req.action_digest.ok_or(INVALID_ARGUMENT)?.hash;
        self.get(&format!("ac/{key}")).await?.ok_or(NOT_FOUND)
    }

    async fn update_result(&self, req: Bytes) -> Result<Bytes, Failed> {
        let req = decode::<msg::UpdateActionResultRequest>(req)?;
        let key = req.action_digest.ok_or(INVALID_ARGUMENT)?.hash;
        let result = Bytes::from(req.action_result.ok_or(INVALID_ARGUMENT)?.encode_to_vec());
        self.put(&format!("ac/{key}"), result.clone()).await?;
        Ok(result) // the record as stored
    }

    async fn find_missing(&self, req: Bytes) -> Result<Bytes, Failed> {
        let req = decode::<msg::FindMissingBlobsRequest>(req)?;
        let found = join_all(req.blob_digests.iter().map(|d| async move {
            // The empty blob is always there, as at bazel-remote.
            if d.size_bytes == 0 {
                return Ok(true);
            }
            self.has(&format!("cas.v2/{}", d.hash)).await
        }))
        .await;
        let mut missing = Vec::new();
        for (d, found) in req.blob_digests.into_iter().zip(found) {
            if !found? {
                missing.push(d);
            }
        }
        Ok(msg::FindMissingBlobsResponse {
            missing_blob_digests: missing,
        }
        .encode_to_vec()
        .into())
    }

    async fn read_blobs(&self, req: Bytes) -> Result<Bytes, Failed> {
        let req = decode::<msg::BatchReadBlobsRequest>(req)?;
        let blobs = join_all(req.digests.iter().map(|d| self.blob(d))).await;
        let responses = req
            .digests
            .into_iter()
            .zip(blobs)
            .map(|(d, blob)| {
                let (code, data) = match blob {
                    Ok(data) => (0, data),
                    Err(status) => (status, Vec::new()),
                };
                msg::ReadBlobResponse {
                    digest: Some(d),
                    data,
                    status: Some(msg::Status { code: code as i32 }),
                }
            })
            .collect();
        Ok(msg::BatchReadBlobsResponse { responses }
            .encode_to_vec()
            .into())
    }

    async fn update_blobs(&self, req: Bytes) -> Result<Bytes, Failed> {
        let req = decode::<msg::BatchUpdateBlobsRequest>(req)?;
        let stored = join_all(req.requests.iter().map(|r| async move {
            let d = r.digest.as_ref().ok_or(INVALID_ARGUMENT)?;
            self.put_blob(d, &r.data).await
        }))
        .await;
        let responses = req
            .requests
            .into_iter()
            .zip(stored)
            .map(|(r, stored)| msg::UpdateResponse {
                digest: r.digest,
                status: Some(msg::Status {
                    code: stored.err().unwrap_or(0) as i32,
                }),
            })
            .collect();
        Ok(msg::BatchUpdateBlobsResponse { responses }
            .encode_to_vec()
            .into())
    }

    /// A ByteStream read, compressed (`compressed-blobs/zstd/`) or not
    /// (`blobs/`): its blob in one `ReadResponse`, as the kernel takes a
    /// compressed read's from the other proxy.
    async fn read(&self, req: Bytes) -> Result<Bytes, Failed> {
        let req = decode::<msg::ReadRequest>(req)?;
        let d = resource_digest(&req.resource_name).ok_or(INVALID_ARGUMENT)?;
        let data = self.blob(&d).await?;
        Ok(msg::ReadResponse { data }.encode_to_vec().into())
    }

    /// A ByteStream write: its requests' data, in order, is the blob
    /// named by the first's resource (`uploads/<id>/blobs/<hash>/<size>`).
    async fn write(&self, reqs: Vec<Bytes>) -> Result<Bytes, Failed> {
        let mut digest = None;
        let mut data = Vec::new();
        for r in reqs {
            let r = decode::<msg::WriteRequest>(r)?;
            if digest.is_none() {
                digest = Some(resource_digest(&r.resource_name).ok_or(INVALID_ARGUMENT)?);
            }
            if r.write_offset as usize != data.len() {
                return Err(INVALID_ARGUMENT);
            }
            data.extend_from_slice(&r.data);
        }
        let d = digest.ok_or(INVALID_ARGUMENT)?;
        self.put_blob(&d, &data).await?;
        Ok(msg::WriteResponse {
            committed_size: data.len() as i64,
        }
        .encode_to_vec()
        .into())
    }

    /// The blob of digest `d`, checked: NOT_FOUND if it's not there, or
    /// isn't what its digest says.
    async fn blob(&self, d: &msg::Digest) -> Result<Vec<u8>, Failed> {
        if d.size_bytes == 0 {
            return Ok(Vec::new());
        }
        let file = self
            .get(&format!("cas.v2/{}", d.hash))
            .await?
            .ok_or(NOT_FOUND)?;
        let data = casblob::decode(&file).map_err(|e| {
            eprintln!("cache-gcs: cas.v2/{}: {e}", d.hash);
            NOT_FOUND
        })?;
        if data.len() as i64 != d.size_bytes || sha256(&data) != d.hash {
            eprintln!("cache-gcs: cas.v2/{}: not the blob its name says", d.hash);
            return Err(NOT_FOUND);
        }
        Ok(data)
    }

    /// Stores `data` as the blob of digest `d`, which it must be.
    async fn put_blob(&self, d: &msg::Digest, data: &[u8]) -> Result<(), Failed> {
        if data.len() as i64 != d.size_bytes || sha256(data) != d.hash {
            return Err(INVALID_ARGUMENT);
        }
        if data.is_empty() {
            return Ok(());
        }
        self.put(&format!("cas.v2/{}", d.hash), casblob::encode(data).into())
            .await
    }

    async fn get(&self, path: &str) -> Result<Option<Bytes>, Failed> {
        let _turn = self.requests.acquire().await.map_err(|_| INTERNAL)?;
        let got = match self.store.get(&Path::from(path)).await {
            Ok(r) => r.bytes().await,
            Err(e) => Err(e),
        };
        match got {
            Ok(b) => Ok(Some(b)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(failed("reading", path, e)),
        }
    }

    async fn has(&self, path: &str) -> Result<bool, Failed> {
        let _turn = self.requests.acquire().await.map_err(|_| INTERNAL)?;
        match self.store.head(&Path::from(path)).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(failed("looking up", path, e)),
        }
    }

    async fn put(&self, path: &str, data: Bytes) -> Result<(), Failed> {
        let _turn = self.requests.acquire().await.map_err(|_| INTERNAL)?;
        match self
            .store
            .put(&Path::from(path), PutPayload::from_bytes(data))
            .await
        {
            Ok(_) => Ok(()),
            Err(e) => Err(failed("writing", path, e)),
        }
    }
}

/// A request to the bucket that failed after `object_store`'s retries:
/// logged, UNAVAILABLE to the kernel.
fn failed(what: &str, path: &str, e: object_store::Error) -> Failed {
    eprintln!("cache-gcs: {what} {path}: {e}");
    UNAVAILABLE
}

/// The request messages in a gRPC-framed body.
fn frames(mut body: Bytes) -> Vec<Bytes> {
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

fn decode<M: Message + Default>(b: Bytes) -> Result<M, Failed> {
    M::decode(b).map_err(|_| INVALID_ARGUMENT)
}

/// The digest at the end of a ByteStream resource name
/// (`.../blobs/<hash>/<size>`).
fn resource_digest(name: &str) -> Option<msg::Digest> {
    let mut parts = name.rsplit('/');
    let size = parts.next()?.parse().ok()?;
    let hash = parts.next()?;
    (hash.len() == 64).then(|| msg::Digest {
        hash: hash.to_string(),
        size_bytes: size,
    })
}

fn sha256(data: &[u8]) -> String {
    let d = ring::digest::digest(&ring::digest::SHA256, data);
    let mut s = String::with_capacity(64);
    for b in d.as_ref() {
        let _ = write!(s, "{b:02x}");
    }
    s
}
