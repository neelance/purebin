//! A web dashboard served by the kernel: the re-run rules (what each
//! program read, what made it restart), the outputs (when they were
//! published), and a live, read-only view of chosen file systems.
//!
//! ```ignore
//! let dash = purebin_dashboard::serve(net);             // port 7000 in `net`
//! dash.rerun(npm_rule).rerun(server_rule);
//! dash.output("node_modules", deps);
//! dash.files("/node_modules", deps.reader());      // browsable, read-only
//! dash.forward_from_host();                             // a free port on the host, printed by xtask
//! ```
//!
//! Only what the harness hands it is shown. The page (one HTML file with
//! a little JavaScript, no external assets) asks for `/api/state` and the
//! current `/api/files?path=...` once a second.
//!
//! Shortcuts: one response per connection (`Connection: close`), GET
//! only; requests are answered only while no thread can run (the kernel
//! polls devices then), so a busy program pauses the dashboard; files are
//! shown as text, up to 64 KiB.

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use purebin::kernel::Subsystem;
use serde::Serialize;
use purebin_posix::fd::{S_IFDIR, S_IFLNK};
use purebin_posix::fs::{Access, FileSystem, Output, Path};
use purebin_net::{KernelConn, KernelListener, Net};
use purebin_posix::rerun::Rule;

const PAGE: &str = include_str!("dashboard.html");
/// Most bytes of a file shown.
const MAX_SHOWN: usize = 64 << 10;

struct Connection {
    conn: KernelConn,
    request: Vec<u8>,
    response: Vec<u8>,
    answered: bool,
}

/// The dashboard (see the [module docs](self)).
pub struct Dashboard {
    net: &'static Net,
    listener: KernelListener,
    connections: RefCell<Vec<Connection>>,
    rules: RefCell<Vec<&'static dyn Rule>>,
    outputs: RefCell<Vec<(&'static str, &'static Output)>>,
    files: RefCell<Vec<(&'static str, &'static dyn FileSystem)>>,
}

/// The dashboard's port in its network namespace.
pub const PORT: u16 = 7000;

/// Serves the dashboard on [`PORT`] in `net`. To open it in a browser:
/// [`forward_from_host`](Dashboard::forward_from_host).
pub fn serve(net: &'static Net) -> &'static Dashboard {
    let listener = net.listen_in_kernel(PORT).unwrap_or_else(|_| panic!("dashboard: port {PORT} is in use"));
    let dash: &'static Dashboard = Box::leak(Box::new(Dashboard {
        net,
        listener,
        connections: RefCell::default(),
        rules: RefCell::default(),
        outputs: RefCell::default(),
        files: RefCell::default(),
    }));
    purebin::kernel::register_subsystem(dash);
    dash
}

impl Dashboard {
    /// Makes it reachable from the host, on any free port there (xtask
    /// prints which: `[xtask] dashboard → http://127.0.0.1:54213/`), so
    /// several kernels with a dashboard can run side by side.
    pub fn forward_from_host(&self) -> &Self {
        // The same number as PORT (the record needs a literal).
        const _: () = assert!(PORT == 7000);
        self.net.forward_from_host(purebin_net::host_port_any!(7000, "dashboard"));
        self
    }

    /// Shows rule `rule` (a [`Rerun`] or a cached action): its program,
    /// restarts, last trigger, reads.
    pub fn rerun(&self, rule: &'static dyn Rule) -> &Self {
        self.rules.borrow_mut().push(rule);
        self
    }

    /// Shows output `output` under `name`: its producer and publishes.
    pub fn output(&self, name: &'static str, output: &'static Output) -> &Self {
        self.outputs.borrow_mut().push((name, output));
        self
    }

    /// Makes file system `fs` browsable at `at` (e.g. `"/node_modules"`).
    pub fn files(&self, at: &'static str, fs: &'static dyn FileSystem) -> &Self {
        assert!(at.starts_with('/') && at.len() > 1 && !at[1..].contains('/'), "dashboard: files at a top-level path like \"/name\": {at}");
        self.files.borrow_mut().push((at, fs));
        self
    }

    /// The response to a request (its head, up to the blank line).
    fn respond(&self, head: &[u8]) -> Vec<u8> {
        let line = head.split(|&b| b == b'\r').next().unwrap_or(b"");
        let mut parts = line.split(|&b| b == b' ');
        let (method, target) = (parts.next().unwrap_or(b""), parts.next().unwrap_or(b""));
        if method != b"GET" {
            return response("405 Method Not Allowed", "text/plain", b"GET only\n");
        }
        let (path, query) = match target.iter().position(|&b| b == b'?') {
            Some(i) => (&target[..i], &target[i + 1..]),
            None => (target, &b""[..]),
        };
        match path {
            b"/" => response("200 OK", "text/html; charset=utf-8", PAGE.as_bytes()),
            b"/api/state" => response("200 OK", "application/json", &self.state()),
            b"/api/files" => {
                let wanted = query
                    .split(|&b| b == b'&')
                    .find_map(|kv| kv.strip_prefix(b"path="))
                    .map(url_decode)
                    .unwrap_or_else(|| b"/".to_vec());
                match self.file(&wanted) {
                    Some(json) => response("200 OK", "application/json", &json),
                    None => response("404 Not Found", "application/json", b"{\"error\":\"not found\"}"),
                }
            }
            _ => response("404 Not Found", "text/plain", b"not found\n"),
        }
    }

    /// `/api/state`: the rules and outputs.
    fn state(&self) -> Vec<u8> {
        let rules = self
            .rules
            .borrow()
            .iter()
            .map(|r| {
                let p = r.program();
                let status = if p.is_waiting() {
                    String::from("waiting")
                } else {
                    match p.exit_status() {
                        Some(code) => format!("exited ({code})"),
                        None => String::from("running"),
                    }
                };
                RuleView {
                    program: p.name(),
                    status,
                    restarts: r.restarts(),
                    note: r.note(),
                    last_restart: r.last_restart().map(|(path, at_ms)| Restart { path: text(&path), at_ms }),
                    reads: r.reads().iter().flat_map(|reads| reads.lines()).collect(),
                }
            })
            .collect();
        let outputs = self
            .outputs
            .borrow()
            .iter()
            .map(|&(name, o)| OutputView { name, producer: o.producer().name(), publishes: o.publishes(), published_at_ms: o.published_at() })
            .collect();
        json(&State { uptime_ms: purebin_posix::time::uptime_ns() / 1_000_000, rules, outputs })
    }

    /// `/api/files?path=...`: a directory's entries, a file's text or a
    /// link's target, as JSON; `None` if there is nothing at `path`.
    fn file(&self, path: &[u8]) -> Option<Vec<u8>> {
        let p = Path::parse(path).ok()?;
        let p = p.as_bytes();
        let path = text(&[b"/", p].concat());
        if p.is_empty() {
            // The root: the file systems shown.
            let entries = self.files.borrow().iter().map(|(at, _)| Entry { name: String::from(&at[1..]), kind: "dir", size: None, target: None }).collect();
            return Some(json(&FileView::Dir { path, kind: "dir", entries }));
        }
        let (top, rest) = match p.iter().position(|&b| b == b'/') {
            Some(i) => (&p[..i], &p[i + 1..]),
            None => (p, &b""[..]),
        };
        let fs = self.files.borrow().iter().find(|(at, _)| at[1..].as_bytes() == top).map(|&(_, fs)| fs)?;
        let node = fs.lookup(rest).ok()?;
        let st = fs.stat(node);
        let view = match st.mode & 0o170000 {
            S_IFDIR => {
                let mut children = fs.children(node);
                children.sort();
                let entries = children
                    .iter()
                    .map(|(name, child)| {
                        let cst = fs.stat(*child);
                        let kind = match cst.mode & 0o170000 {
                            S_IFDIR => "dir",
                            S_IFLNK => "link",
                            _ => "file",
                        };
                        Entry { name: text(name), kind, size: Some(cst.size), target: fs.readlink(*child).map(text) }
                    })
                    .collect();
                FileView::Dir { path, kind: "dir", entries }
            }
            S_IFLNK => FileView::Link { path, kind: "link", target: text(fs.readlink(node).unwrap_or(b"")) },
            _ => {
                let file = fs.open(node, Access::READ).ok()?;
                let mut data = alloc::vec![0; MAX_SHOWN.min(st.size as usize)];
                let mut n = 0;
                while n < data.len() {
                    match file.read(&mut data[n..], n) {
                        Ok(0) | Err(_) => break,
                        Ok(k) => n += k,
                    }
                }
                data.truncate(n);
                FileView::File { path, kind: "file", size: st.size, truncated: (st.size as usize) > n, text: text(&data) }
            }
        };
        Some(json(&view))
    }
}

// What the page reads, as JSON. Fields are written in declaration order
// (the devserver test compares one response byte for byte).

/// `/api/state`.
#[derive(Serialize)]
struct State {
    uptime_ms: u64,
    rules: Vec<RuleView>,
    outputs: Vec<OutputView>,
}

#[derive(Serialize)]
struct RuleView {
    program: &'static str,
    /// `running`, `waiting` or `exited (code)`.
    status: String,
    restarts: u32,
    note: Option<String>,
    last_restart: Option<Restart>,
    /// What the program read, a line per path.
    reads: Vec<String>,
}

#[derive(Serialize)]
struct Restart {
    path: String,
    at_ms: u64,
}

#[derive(Serialize)]
struct OutputView {
    name: &'static str,
    producer: &'static str,
    publishes: u32,
    published_at_ms: Option<u64>,
}

/// `/api/files?path=...`: `kind` is `dir`, `link` or `file`.
#[derive(Serialize)]
#[serde(untagged)]
enum FileView {
    Dir { path: String, kind: &'static str, entries: Vec<Entry> },
    Link { path: String, kind: &'static str, target: String },
    /// Up to 64 KiB of the file as text (`truncated` if there's more).
    File { path: String, kind: &'static str, size: i64, truncated: bool, text: String },
}

/// A directory entry; `size` and `target` only where they apply.
#[derive(Serialize)]
struct Entry {
    name: String,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
}

fn json(value: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("dashboard: JSON of plain data")
}

/// `s` as text (invalid UTF-8 replaced).
fn text(s: &[u8]) -> String {
    String::from_utf8_lossy(s).into_owned()
}

impl Subsystem for Dashboard {
    fn poll(&self) -> bool {
        let mut conns = self.connections.borrow_mut();
        while let Some(conn) = self.listener.accept() {
            conns.push(Connection { conn, request: Vec::new(), response: Vec::new(), answered: false });
        }
        conns.retain_mut(|c| {
            let open = c.conn.read(&mut c.request);
            if !c.answered {
                if let Some(end) = c.request.windows(4).position(|w| w == b"\r\n\r\n") {
                    c.response = self.respond(&c.request[..end]);
                    c.answered = true;
                } else if !open || c.request.len() > 16 << 10 {
                    return false; // gone, or not HTTP
                }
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
}

fn response(status: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut r = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    r.extend_from_slice(body);
    r
}

/// Decodes `%xx` and `+` in a query value.
fn url_decode(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        match s[i] {
            b'%' if i + 2 < s.len() => {
                let hex = core::str::from_utf8(&s[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(b) => {
                        out.push(b);
                        i += 3;
                        continue;
                    }
                    None => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    out
}
