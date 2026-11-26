//! A web dashboard: the programs of the re-run rules (what each read,
//! what made it restart, the terminal output of its last run), and links
//! to other pages in the same `Net`, such as the file tree
//! (`purebin_dashboard_files`).
//!
//! ```ignore
//! let dash = purebin_dashboard::serve(k, net);        // a program, port 7000 in `net`
//! dash.rerun(npm_rule).rerun(server_rule);
//! let tree = purebin_dashboard_files::serve(k, net);  // a program, port 7001
//! tree.show("/node_modules", deps.reader());          // browsable, read-only
//! dash.link("Files", purebin_dashboard_files::PORT);
//! dash.reachable_from_host();                           // reachable from the Mac (xtask prints where)
//! tree.reachable_from_host();
//! ```
//!
//! It's a program (`bin/dashboard`, from `user/`: Rust std, static) with
//! its own syscall table, like the file tree. It sees only
//! what the harness hands it, as one file: `/state/state.json`, made by
//! the kernel each time it's opened ([`sys::fs::Generated`]). Its page
//! (one HTML file with a little JavaScript, no external assets) asks for
//! `/api/state`, that file, once a second.
//!
//! A program's terminal output is what it writes to the console (its
//! stdout and stderr; [`sys::console::tap`]), kept from the start of its
//! current or last run: the last [`OUTPUT_KEPT`] bytes.
//!
//! Shortcuts: one response per connection (`Connection: close`), GET
//! only, one request at a time. A link goes to the same host as the page
//! at the linked port (the kernel's own address).

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicPtr, Ordering};

use purebin::{Kernel, Program, Subsystem};
use purebin_net::{Net, Sockets};
use purebin_posix as sys;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Generated, Ram};
use purebin_posix::rerun::Rule;
use serde::Serialize;

/// The dashboard (see the [module docs](self)).
pub struct Dashboard {
    program: &'static Program,
    net: &'static Net,
    rules: RefCell<Vec<&'static dyn Rule>>,
    /// The terminal output of the rules' programs: since the start of
    /// their current or last run.
    terminals: RefCell<Vec<Terminal>>,
    links: RefCell<Vec<(&'static str, u16)>>,
}

/// The dashboard's port in its network namespace.
pub const PORT: u16 = 7000;

/// How much of a run's terminal output is kept (its end).
pub const OUTPUT_KEPT: usize = 64 << 10;

/// A program's terminal output.
struct Terminal {
    program: &'static Program,
    bytes: Vec<u8>,
    /// Bytes dropped from the front (more than [`OUTPUT_KEPT`]).
    dropped: usize,
}

/// The dashboard, for the console tap (a plain `fn`).
static DASHBOARD: AtomicPtr<Dashboard> = AtomicPtr::new(core::ptr::null_mut());

/// The console tap: keeps what a rule's program wrote.
fn record(p: &'static Program, bytes: &[u8]) {
    // SAFETY: set once to a leaked (`'static`) dashboard.
    let Some(dash) = (unsafe { DASHBOARD.load(Ordering::Relaxed).as_ref() }) else { return };
    let mut terminals = dash.terminals.borrow_mut();
    if let Some(t) = terminals.iter_mut().find(|t| core::ptr::eq(t.program, p)) {
        t.bytes.extend_from_slice(bytes);
        if t.bytes.len() > OUTPUT_KEPT {
            let cut = t.bytes.len() - OUTPUT_KEPT * 3 / 4;
            t.bytes.drain(..cut);
            t.dropped += cut;
        }
    }
}

/// Starts the dashboard program on [`PORT`] in `net`, showing nothing
/// until [`Dashboard::rerun`] and the rest. To open it in a browser:
/// [`reachable_from_host`](Dashboard::reachable_from_host).
pub fn serve(k: &mut Kernel, net: &'static Net) -> &'static Dashboard {
    const _: () = assert!(PORT == 7000); // the argument below
    let p = k.program(purebin::include_aligned!("../bin/dashboard"), &["dashboard", "7000"]);
    p.named("dashboard");
    let dash: &'static Dashboard = Box::leak(Box::new(Dashboard {
        program: p,
        net,
        rules: RefCell::default(),
        terminals: RefCell::default(),
        links: RefCell::default(),
    }));
    DASHBOARD.store(dash as *const Dashboard as *mut Dashboard, Ordering::Relaxed);
    sys::console::tap(record);
    purebin::register_subsystem(dash);
    // All it sees: its state, made at each open.
    let state = Generated::new();
    state.file("state.json", move || dash.state());
    let root = Ram::new();
    let fds = Fds::new();
    let files = Files::new(fds, root);
    files.mount("/state", state);
    Sockets::new(net, fds).register(p);
    purebin::syscalls!(p, {
        // Rust's runtime and musl: memory, the main thread, signals.
        BRK               => sys::mem::brk,
        MMAP              => sys::mem::mmap,
        MUNMAP            => sys::mem::munmap,
        MPROTECT          => sys::ignore,
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,
        SIGALTSTACK       => sys::signal::sigaltstack_ignore,
        PPOLL             => sys::console::ppoll_none_ready, // std checks stdin/out/err are open
        EXIT_GROUP        => sys::process::exit,

        // Connections are closed after each response; a panic message goes
        // to stderr.
        CLOSE             => fds.close(),
        FCNTL             => fds.fcntl(),
        WRITE             => fds.write(),
        WRITEV            => fds.writev(),

        // Its state file.
        OPENAT            => files.openat(),
        READ              => fds.read(),
    });
    dash
}

impl Dashboard {
    /// Makes it reachable from the host, at the kernel's own address
    /// (xtask prints it: `[xtask] dashboard (port 7000) →
    /// http://devserver-host.local:7000/`).
    pub fn reachable_from_host(&self) -> &Self {
        // The same number as PORT (the record needs a literal).
        const _: () = assert!(PORT == 7000);
        self.net.reachable_from_host(purebin_net::host_port!(7000, "dashboard"));
        self
    }

    /// The program (e.g. to name or restart it).
    pub fn program(&self) -> &'static Program {
        self.program
    }

    /// Shows rule `rule` (a [`Rerun`](sys::rerun::Rerun) or a cached
    /// action): its program, restarts, last trigger, reads, and the
    /// terminal output of the program's last run.
    pub fn rerun(&self, rule: &'static dyn Rule) -> &Self {
        self.rules.borrow_mut().push(rule);
        self.terminals.borrow_mut().push(Terminal { program: rule.program(), bytes: Vec::new(), dropped: 0 });
        self
    }

    /// Links to the page served on `port` in the same `Net` (e.g. the
    /// file tree program, `purebin_dashboard_files::PORT`), labelled `label`.
    pub fn link(&self, label: &'static str, port: u16) -> &Self {
        self.links.borrow_mut().push((label, port));
        self
    }

    /// `/state/state.json` (the page's `/api/state`): the rules and links.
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
                    output: self.output_of(p),
                }
            })
            .collect();
        let links = self.links.borrow().iter().map(|&(label, port)| Link { label, port }).collect();
        json(&State { uptime_ms: purebin_posix::time::uptime_ns() / 1_000_000, rules, links })
    }

    /// What `p` wrote to the console in its current or last run.
    fn output_of(&self, p: &Program) -> String {
        let terminals = self.terminals.borrow();
        let Some(t) = terminals.iter().find(|t| core::ptr::eq(t.program, p)) else { return String::new() };
        let text = text(&t.bytes);
        if t.dropped > 0 { format!("[{} bytes before this not kept]\n{text}", t.dropped) } else { text }
    }
}

impl Subsystem for Dashboard {
    /// A rule's program starts another run: its output starts empty.
    fn run_starting(&self, p: &'static Program) {
        if let Some(t) = self.terminals.borrow_mut().iter_mut().find(|t| core::ptr::eq(t.program, p)) {
            t.bytes.clear();
            t.dropped = 0;
        }
    }
}

// What the page reads, as JSON.

/// `/api/state`.
#[derive(Serialize)]
struct State {
    uptime_ms: u64,
    rules: Vec<RuleView>,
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
    /// Its terminal output (stdout and stderr) since its current or last
    /// run started.
    output: String,
}

#[derive(Serialize)]
struct Restart {
    path: String,
    at_ms: u64,
}

fn json(value: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("dashboard: JSON of plain data")
}

/// `s` as text (invalid UTF-8 replaced).
fn text(s: &[u8]) -> String {
    String::from_utf8_lossy(s).into_owned()
}
