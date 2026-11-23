//! A web dashboard served by the kernel: the re-run rules (what each
//! program read, what made it restart), the outputs (when they were
//! published), and a live, read-only view of chosen file systems.
//!
//! ```ignore
//! let dash = sys::dashboard::serve(net, 7000);      // port 7000 in `net`
//! dash.rerun(npm_rule).rerun(server_rule);
//! dash.output("node_modules", deps);
//! dash.files("/node_modules", deps.reader());      // browsable, read-only
//! net.forward_from_host(purebin::host_port!(7000)); // http://127.0.0.1:7000/ on the host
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

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::fmt::Write;

use crate::kernel::Subsystem;
use crate::sys::fd::{S_IFDIR, S_IFLNK};
use crate::sys::fs::{Access, FileSystem, Output, Path};
use crate::sys::net::{KernelConn, KernelListener, Net};
use crate::kernel::Program;
use crate::sys::fs::Reads;
use crate::sys::rerun::Rerun;

/// What the dashboard shows of a rule that (re)runs a program: a
/// [`Rerun`], or a cached action ([`sys::cache`](crate::sys::cache)).
pub trait Rule {
    /// The program it runs.
    fn program(&self) -> &'static Program;
    /// How often it restarted the program.
    fn restarts(&self) -> u32;
    /// The path whose change caused the last restart, and when (ms since boot).
    fn last_restart(&self) -> Option<(Vec<u8>, u64)>;
    /// What the program read.
    fn reads(&self) -> &[&'static Reads];
    /// A line about it (e.g. cache hits).
    fn note(&self) -> Option<String> {
        None
    }
}

impl Rule for Rerun {
    fn program(&self) -> &'static Program {
        Rerun::program(self)
    }
    fn restarts(&self) -> u32 {
        Rerun::restarts(self)
    }
    fn last_restart(&self) -> Option<(Vec<u8>, u64)> {
        Rerun::last_restart(self)
    }
    fn reads(&self) -> &[&'static Reads] {
        Rerun::reads(self)
    }
}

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
    listener: KernelListener,
    connections: RefCell<Vec<Connection>>,
    rules: RefCell<Vec<&'static dyn Rule>>,
    outputs: RefCell<Vec<(&'static str, &'static Output)>>,
    files: RefCell<Vec<(&'static str, &'static dyn FileSystem)>>,
}

/// Serves the dashboard on `port` in `net`. Forward the port from the
/// host to open it in a browser.
pub fn serve(net: &'static Net, port: u16) -> &'static Dashboard {
    let listener = net.listen_in_kernel(port).unwrap_or_else(|_| panic!("dashboard: port {port} is in use"));
    let dash: &'static Dashboard = Box::leak(Box::new(Dashboard {
        listener,
        connections: RefCell::default(),
        rules: RefCell::default(),
        outputs: RefCell::default(),
        files: RefCell::default(),
    }));
    crate::kernel::register_subsystem(dash);
    dash
}

impl Dashboard {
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
            b"/api/state" => response("200 OK", "application/json", self.state().as_bytes()),
            b"/api/files" => {
                let wanted = query
                    .split(|&b| b == b'&')
                    .find_map(|kv| kv.strip_prefix(b"path="))
                    .map(url_decode)
                    .unwrap_or_else(|| b"/".to_vec());
                match self.file(&wanted) {
                    Some(json) => response("200 OK", "application/json", json.as_bytes()),
                    None => response("404 Not Found", "application/json", b"{\"error\":\"not found\"}"),
                }
            }
            _ => response("404 Not Found", "text/plain", b"not found\n"),
        }
    }

    /// `/api/state`: the rules and outputs.
    fn state(&self) -> String {
        let mut j = String::new();
        let _ = write!(j, "{{\"uptime_ms\":{},\"rules\":[", crate::sys::time::uptime_ns() / 1_000_000);
        for (i, r) in self.rules.borrow().iter().enumerate() {
            let p = r.program();
            let status = if p.is_waiting() {
                String::from("waiting")
            } else {
                match p.exit_status() {
                    Some(code) => format!("exited ({code})"),
                    None => String::from("running"),
                }
            };
            if i > 0 {
                j.push(',');
            }
            j.push_str("{\"program\":");
            json_str(&mut j, p.name().as_bytes());
            j.push_str(",\"status\":");
            json_str(&mut j, status.as_bytes());
            let _ = write!(j, ",\"restarts\":{},\"note\":", r.restarts());
            match r.note() {
                Some(n) => json_str(&mut j, n.as_bytes()),
                None => j.push_str("null"),
            }
            j.push_str(",\"last_restart\":");
            match r.last_restart() {
                Some((path, at)) => {
                    j.push_str("{\"path\":");
                    json_str(&mut j, &path);
                    let _ = write!(j, ",\"at_ms\":{at}}}");
                }
                None => j.push_str("null"),
            }
            j.push_str(",\"reads\":[");
            let mut first = true;
            for reads in r.reads() {
                for line in reads.lines() {
                    if !first {
                        j.push(',');
                    }
                    first = false;
                    json_str(&mut j, line.as_bytes());
                }
            }
            j.push_str("]}");
        }
        j.push_str("],\"outputs\":[");
        for (i, (name, o)) in self.outputs.borrow().iter().enumerate() {
            if i > 0 {
                j.push(',');
            }
            j.push_str("{\"name\":");
            json_str(&mut j, name.as_bytes());
            j.push_str(",\"producer\":");
            json_str(&mut j, o.producer().name().as_bytes());
            let _ = write!(j, ",\"publishes\":{},\"published_at_ms\":", o.publishes());
            match o.published_at() {
                Some(at) => {
                    let _ = write!(j, "{at}");
                }
                None => j.push_str("null"),
            }
            j.push('}');
        }
        j.push_str("]}");
        j
    }

    /// `/api/files?path=...`: a directory's entries, a file's text or a
    /// link's target, as JSON; `None` if there is nothing at `path`.
    fn file(&self, path: &[u8]) -> Option<String> {
        let mut j = String::new();
        let p = Path::parse(path).ok()?;
        let p = p.as_bytes();
        j.push_str("{\"path\":");
        json_str(&mut j, &[b"/", p].concat());
        if p.is_empty() {
            // The root: the file systems shown.
            j.push_str(",\"kind\":\"dir\",\"entries\":[");
            for (i, (at, _)) in self.files.borrow().iter().enumerate() {
                if i > 0 {
                    j.push(',');
                }
                j.push_str("{\"name\":");
                json_str(&mut j, at[1..].as_bytes());
                j.push_str(",\"kind\":\"dir\"}");
            }
            j.push_str("]}");
            return Some(j);
        }
        let (top, rest) = match p.iter().position(|&b| b == b'/') {
            Some(i) => (&p[..i], &p[i + 1..]),
            None => (p, &b""[..]),
        };
        let fs = self.files.borrow().iter().find(|(at, _)| at[1..].as_bytes() == top).map(|&(_, fs)| fs)?;
        let node = fs.lookup(rest).ok()?;
        let st = fs.stat(node);
        match st.mode & 0o170000 {
            S_IFDIR => {
                j.push_str(",\"kind\":\"dir\",\"entries\":[");
                let mut children = fs.children(node);
                children.sort();
                for (i, (name, child)) in children.iter().enumerate() {
                    let cst = fs.stat(*child);
                    let kind = match cst.mode & 0o170000 {
                        S_IFDIR => "dir",
                        S_IFLNK => "link",
                        _ => "file",
                    };
                    if i > 0 {
                        j.push(',');
                    }
                    j.push_str("{\"name\":");
                    json_str(&mut j, name);
                    let _ = write!(j, ",\"kind\":\"{kind}\",\"size\":{}", cst.size);
                    if let Some(target) = fs.readlink(*child) {
                        j.push_str(",\"target\":");
                        json_str(&mut j, target);
                    }
                    j.push('}');
                }
                j.push_str("]}");
            }
            S_IFLNK => {
                j.push_str(",\"kind\":\"link\",\"target\":");
                json_str(&mut j, fs.readlink(node).unwrap_or(b""));
                j.push('}');
            }
            _ => {
                let file = fs.open(node, Access::READ).ok()?;
                let mut data = alloc::vec![0; MAX_SHOWN.min(st.size as usize)];
                let mut n = 0;
                while n < data.len() {
                    match file.read_at(&mut data[n..], n) {
                        Ok(0) | Err(_) => break,
                        Ok(k) => n += k,
                    }
                }
                data.truncate(n);
                let _ = write!(j, ",\"kind\":\"file\",\"size\":{},\"truncated\":{},\"text\":", st.size, (st.size as usize) > n);
                json_str(&mut j, &data);
                j.push('}');
            }
        }
        Some(j)
    }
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

/// `s` as a JSON string (invalid UTF-8 replaced).
fn json_str(j: &mut String, s: &[u8]) {
    j.push('"');
    for c in String::from_utf8_lossy(s).chars() {
        match c {
            '"' => j.push_str("\\\""),
            '\\' => j.push_str("\\\\"),
            '\n' => j.push_str("\\n"),
            '\r' => j.push_str("\\r"),
            '\t' => j.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(j, "\\u{:04x}", c as u32);
            }
            c => j.push(c),
        }
    }
    j.push('"');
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
