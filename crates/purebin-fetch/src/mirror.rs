//! A mirror of an HTTPS server's immutable files, served over plain HTTP
//! in a [`Net`] by the kernel: `GET /<path>` is `<upstream>/<path>`, taken
//! from the cache or fetched by the downloads' fetcher
//! ([`Downloads::file`]), then cached by URL. Programs in that `Net` (and
//! only those) reach it; they need no network, DNS or TLS of their own.
//!
//! ```ignore
//! let downloads = purebin_fetch::download::Downloads::new(k, cache, host_net);
//! downloads.allow(purebin_net::outbound!("registry.npmjs.org", 443));
//! let net = purebin_net::Net::new();                 // npm's: the mirror only
//! Mirror::serve(downloads, net, 4873, "https://registry.npmjs.org", |path| path.contains("/-/"));
//! // npm ... --registry http://127.0.0.1:4873/
//! ```
//!
//! Only paths `immutable` accepts are served (for npm: tarballs, whose
//! content never changes for a URL, and which npm checks against the
//! lockfile's integrity); anything else is a 404, logged: a server's
//! changing answers (npm's package metadata) would be frozen by a cache
//! keyed by URL. Unless the harness asks for exactly that: with
//! [`snapshot(label)`](Mirror::snapshot), other paths are served as they
//! were when first fetched under that label.
//!
//! A file the mirror can't fetch (the network, the server) is an input
//! the kernel couldn't give: the run of the program that asked is aborted
//! ([`Process::abort`](purebin_machine::Process::abort)), not answered, and a
//! rule starts it again later.
//!
//! Shortcuts: GET only, one request per connection (`Connection: close`);
//! the fetched bytes aren't checked (the client does: npm against the
//! lockfile), so a wrong file stays cached under its URL.

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::str;

use purebin_machine::hash::sha256;
use purebin_machine::subsystem;
use purebin_machine::subsystem::Subsystem;
use purebin_net::{KernelConn, KernelListener, Net};

use crate::download::{Downloads, Fetch, Hash};

/// A connection being answered.
struct Connection {
    conn: KernelConn,
    request: Vec<u8>,
    /// The file it asked for, while it's fetched, and its URL.
    waiting: Option<(Rc<Fetch>, String)>,
    response: Vec<u8>,
    answered: bool,
}

/// The mirror (see the [module docs](self)).
pub struct Mirror {
    downloads: &'static Downloads,
    upstream: &'static str,
    immutable: fn(&str) -> bool,
    /// Other paths are served from a snapshot with this label
    /// ([`snapshot`](Mirror::snapshot)), if one is named.
    snapshot: Cell<Option<&'static str>>,
    listener: KernelListener,
    connections: RefCell<Vec<Connection>>,
    /// Requests answered: from the cache, fetched, refused.
    hits: Cell<u32>,
    fetched: Cell<u32>,
    refused: Cell<u32>,
}

impl Mirror {
    /// Serves `upstream` (`https://host`, no trailing `/`) on `port` in
    /// `net`: the paths `immutable` accepts.
    pub fn serve(
        downloads: &'static Downloads,
        net: &'static Net,
        port: u16,
        upstream: &'static str,
        immutable: fn(&str) -> bool,
    ) -> &'static Mirror {
        let listener = net
            .listen_in_kernel(port)
            .unwrap_or_else(|_| panic!("mirror: port {port} is in use"));
        let m: &'static Mirror = Box::leak(Box::new(Mirror {
            downloads,
            upstream,
            immutable,
            snapshot: Cell::new(None),
            listener,
            connections: RefCell::default(),
            hits: Cell::new(0),
            fetched: Cell::new(0),
            refused: Cell::new(0),
        }));
        subsystem::register_subsystem(m);
        m
    }

    /// Also serves the paths that aren't immutable (npm's package
    /// metadata), each as it was when first fetched under `label`, then
    /// cached by label and URL: a snapshot of the server, frozen from then
    /// on. The label is in the code (e.g. the date it was taken), so a new
    /// label is a new snapshot, and removing the call removes it from the
    /// kernel (and from its cache keys). The same label on another
    /// machine may freeze other contents.
    pub fn snapshot(&self, label: &'static str) -> &Self {
        self.snapshot.set(Some(label));
        self
    }

    /// Starts answering the request whose head is `head`: at once, or
    /// once its file is fetched.
    fn request(&self, c: &mut Connection, head: &[u8]) {
        let line = head.split(|&b| b == b'\r').next().unwrap_or(b"");
        let mut parts = line.split(|&b| b == b' ');
        let (method, target) = (parts.next().unwrap_or(b""), parts.next().unwrap_or(b""));
        let path = str::from_utf8(target).unwrap_or("");
        let path = path.split('?').next().unwrap_or("");
        if method != b"GET" {
            c.response = response("405 Method Not Allowed", "text/plain", b"GET only\n");
            return;
        }
        let snapshot = if (self.immutable)(path) {
            None
        } else {
            self.snapshot.get()
        };
        if !path.starts_with('/')
            || path.contains("..")
            || !((self.immutable)(path) || snapshot.is_some())
        {
            purebin_machine::klog!("mirror: {path}: not served (not immutable)");
            self.refused.set(self.refused.get() + 1);
            c.response = response("404 Not Found", "text/plain", b"not served by the mirror\n");
            return;
        }
        let url = format!("{}{path}", self.upstream);
        let key = match snapshot {
            None => sha256(format!("mirror\0{url}").as_bytes()),
            Some(label) => sha256(format!("mirror snapshot\0{label}\0{url}").as_bytes()),
        };
        let fetch = self.downloads.file(
            &url,
            Hash::Checked {
                key,
                check: |_| true,
                what: "a mirrored file",
            },
        );
        c.waiting = Some((fetch, url));
    }
}

impl Subsystem for Mirror {
    fn poll(&self) -> bool {
        let mut conns = self.connections.borrow_mut();
        while let Some(conn) = self.listener.accept() {
            conns.push(Connection {
                conn,
                request: Vec::new(),
                waiting: None,
                response: Vec::new(),
                answered: false,
            });
        }
        conns.retain_mut(|c| {
            let open = c.conn.read(&mut c.request);
            if !c.answered {
                if let Some(end) = c.request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = c.request[..end].to_vec();
                    self.request(c, &head);
                    c.answered = true;
                } else if !open || c.request.len() > 16 << 10 {
                    return false; // gone, or not HTTP
                }
            }
            if let Some((f, url)) = &c.waiting {
                if !f.done() {
                    return true;
                }
                let Some(data) = f.take() else {
                    // Not the program's input: its run ends here.
                    if let Some(p) = c.conn.client() {
                        purebin_machine::klog!("mirror: {url} couldn't be fetched");
                        p.abort("the mirror couldn't fetch a file it asked for");
                    }
                    c.conn.close();
                    return false;
                };
                let count = if f.from_cache() {
                    &self.hits
                } else {
                    &self.fetched
                };
                count.set(count.get() + 1);
                c.response = response("200 OK", "application/octet-stream", &data);
                c.waiting = None;
            }
            while !c.response.is_empty() {
                let n = c.conn.write(&c.response);
                if n == 0 {
                    break;
                }
                c.response.drain(..n);
            }
            if c.answered && c.response.is_empty() {
                c.conn.close();
                return false; // all queued: the rest is the network's
            }
            true
        });
        false
    }

    fn keeps_alive(&self) -> bool {
        // A client waits for an answer that a fetch will bring.
        self.connections
            .borrow()
            .iter()
            .any(|c| c.waiting.is_some() || !c.response.is_empty())
    }

    fn summary(&self) {
        purebin_machine::klog!(
            "  mirror {}: {} from the cache, {} fetched, {} refused",
            self.upstream,
            self.hits.get(),
            self.fetched.get(),
            self.refused.get()
        );
    }
}

fn response(status: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut r = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    r.extend_from_slice(body);
    r
}
