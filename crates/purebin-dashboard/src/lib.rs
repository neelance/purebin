//! A web dashboard served by the kernel: the re-run rules (what each
//! program read, what made it restart), the outputs (when they were
//! published), and links to other pages the kernel serves, such as the
//! file tree program ([`files`]).
//!
//! ```ignore
//! let dash = purebin_dashboard::serve(net);             // port 7000 in `net`
//! dash.rerun(npm_rule).rerun(server_rule);
//! dash.output("node_modules", deps);
//! let tree = purebin_dashboard::files::serve(k, net);   // a program, port 7001
//! tree.show("/node_modules", deps.reader());            // browsable, read-only
//! dash.link("Files", purebin_dashboard::files::PORT);
//! dash.forward_from_host();                             // reachable from the Mac (xtask prints where)
//! tree.forward_from_host();
//! ```
//!
//! Only what the harness hands it is shown. The page (one HTML file with
//! a little JavaScript, no external assets) asks for `/api/state` once a
//! second.
//!
//! Shortcuts: one response per connection (`Connection: close`), GET
//! only; requests are answered only while no thread can run (the kernel
//! polls devices then), so a busy program pauses the dashboard. A link
//! goes to the same host as the page at the linked port: right when the
//! kernel has its own address (vmnet), not with forwarded ports.

#![no_std]

extern crate alloc;

pub mod files;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use purebin::kernel::Subsystem;
use serde::Serialize;
use purebin_posix::fs::Output;
use purebin_net::{KernelConn, KernelListener, Net};
use purebin_posix::rerun::Rule;

const PAGE: &str = include_str!("dashboard.html");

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
    links: RefCell<Vec<(&'static str, u16)>>,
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
        links: RefCell::default(),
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

    /// Links to the page served on `port` in the same `Net` (e.g. the
    /// file tree program, [`files::PORT`]), labelled `label`.
    pub fn link(&self, label: &'static str, port: u16) -> &Self {
        self.links.borrow_mut().push((label, port));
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
        let path = target.split(|&b| b == b'?').next().unwrap_or(b"");
        match path {
            b"/" => response("200 OK", "text/html; charset=utf-8", PAGE.as_bytes()),
            b"/api/state" => response("200 OK", "application/json", &self.state()),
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
        let links = self.links.borrow().iter().map(|&(label, port)| Link { label, port }).collect();
        json(&State { uptime_ms: purebin_posix::time::uptime_ns() / 1_000_000, rules, outputs, links })
    }
}

// What the page reads, as JSON.

/// `/api/state`.
#[derive(Serialize)]
struct State {
    uptime_ms: u64,
    rules: Vec<RuleView>,
    outputs: Vec<OutputView>,
    links: Vec<Link>,
}

/// A page in the same `Net`, at the page's host.
#[derive(Serialize)]
struct Link {
    label: &'static str,
    port: u16,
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

