//! A web dashboard: the re-run rules (what each program read, what made
//! it restart), the outputs (when they were published), and links to
//! other pages in the same `Net`, such as the file tree
//! (`purebin_dashboard_files`).
//!
//! ```ignore
//! let dash = purebin_dashboard::serve(k, net);        // a program, port 7000 in `net`
//! dash.rerun(npm_rule).rerun(server_rule);
//! dash.output("node_modules", deps);
//! let tree = purebin_dashboard_files::serve(k, net);  // a program, port 7001
//! tree.show("/node_modules", deps.reader());          // browsable, read-only
//! dash.link("Files", purebin_dashboard_files::PORT);
//! dash.forward_from_host();                           // reachable from the Mac (xtask prints where)
//! tree.forward_from_host();
//! ```
//!
//! It's a program (`bin/dashboard`, from `user/`: Rust std, static) with
//! its own syscall table, like the file tree. It sees only
//! what the harness hands it, as one file: `/state/state.json`, made by
//! the kernel each time it's opened ([`sys::fs::Generated`]). Its page
//! (one HTML file with a little JavaScript, no external assets) asks for
//! `/api/state`, that file, once a second.
//!
//! Shortcuts: one response per connection (`Connection: close`), GET
//! only, one request at a time. A link goes to the same host as the page
//! at the linked port: right when the kernel has its own address
//! (vmnet), not with forwarded ports.

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use purebin::{Kernel, Program};
use purebin_net::{Net, Sockets};
use purebin_posix as sys;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Generated, Output, Ram};
use purebin_posix::rerun::Rule;
use serde::Serialize;

/// The dashboard (see the [module docs](self)).
pub struct Dashboard {
    program: &'static Program,
    net: &'static Net,
    rules: RefCell<Vec<&'static dyn Rule>>,
    outputs: RefCell<Vec<(&'static str, &'static Output)>>,
    links: RefCell<Vec<(&'static str, u16)>>,
}

/// The dashboard's port in its network namespace.
pub const PORT: u16 = 7000;

/// Starts the dashboard program on [`PORT`] in `net`, showing nothing
/// until [`Dashboard::rerun`] and the rest. To open it in a browser:
/// [`forward_from_host`](Dashboard::forward_from_host).
pub fn serve(k: &mut Kernel, net: &'static Net) -> &'static Dashboard {
    const _: () = assert!(PORT == 7000); // the argument below
    let p = k.program(purebin::include_aligned!("../bin/dashboard"), &["dashboard", "7000"]);
    p.named("dashboard");
    let dash: &'static Dashboard = Box::leak(Box::new(Dashboard {
        program: p,
        net,
        rules: RefCell::default(),
        outputs: RefCell::default(),
        links: RefCell::default(),
    }));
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
    /// Makes it reachable from the host, on any free port there (xtask
    /// prints which: `[xtask] dashboard → http://127.0.0.1:54213/`), so
    /// several kernels with a dashboard can run side by side.
    pub fn forward_from_host(&self) -> &Self {
        // The same number as PORT (the record needs a literal).
        const _: () = assert!(PORT == 7000);
        self.net.forward_from_host(purebin_net::host_port_any!(7000, "dashboard"));
        self
    }

    /// The program (e.g. to name or restart it).
    pub fn program(&self) -> &'static Program {
        self.program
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
    /// file tree program, `purebin_dashboard_files::PORT`), labelled `label`.
    pub fn link(&self, label: &'static str, port: u16) -> &Self {
        self.links.borrow_mut().push((label, port));
        self
    }

    /// `/state/state.json` (the page's `/api/state`): the rules,
    /// outputs and links.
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
