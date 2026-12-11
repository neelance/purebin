//! A web dashboard: tools' runs (what each read, what made it execute
//! again, the terminal output of its last execution) and links to other
//! pages in the same `Net`, such as the file tree
//! (`purebin_dashboard_files`).
//!
//! ```ignore
//! let dash = purebin_dashboard::serve(k, net);        // a program, port 7000 in `net`: what the goals need
//! let tree = purebin_dashboard_files::serve(k, net);  // a program, port 7001
//! tree.show("/node_modules", npm);          // browsable, read-only
//! dash.link("Files", purebin_dashboard_files::PORT);
//! dash.reachable_from_host();                           // reachable from the Mac (xtask prints where)
//! tree.reachable_from_host();
//! ```
//!
//! It's a program (`bin/dashboard`, from `user/`: Rust std, static) with
//! its own syscall table, like the file tree. It shows what the kernel's
//! goals need (`purebin_run::graph::needed`, walked at each refresh): each
//! run, and each step made of runs ([`Node::group`]: a map's, a
//! [`group`](purebin_run::graph::group)) as one entry, its runs not shown
//! again on their own. The program sees that as files the kernel makes
//! each time they're opened
//! ([`purebin_posix::fs::Generated`]): `/state/state.json`, and
//! `/state/reads-<id>` for each run shown so far. Its page
//! (`user/src/dashboard.html`, with a little JavaScript, no external
//! assets) asks for the state as `/api/state`, again a second after each
//! answer. The HTTP server is the `user/` crate's library, which the file
//! tree uses too.
//!
//! The page is a list of tools. Each run is shown by its name
//! ([`Run::name`]: the tool's, or one per run such as Node's script), the
//! command line, and its last execution ([`Run::last_execution`]), one
//! that happened or one restored from the action cache: its state, what
//! started it, its terminal output (unfolded while it runs or after it
//! failed), and how many paths it read, linking to a page that lists them
//! all (`user/src/reads.html`, `/api/reads?run=<id>`). Nothing else about
//! it is asked for. A group shows its counts and a bar, its nested
//! groups, and its runs executing or failed. Entries come in the goals'
//! order, inputs first: a step where its parts would be.
//!
//! The server is hyper on one thread (`user/src/lib.rs`, shared with
//! `purebin-dashboard-files`): connections kept open and answered side by
//! side, so one a browser opened ahead of time and left idle holds up no
//! other. Shortcut: GET (and HEAD) only. A link goes to the same host as
//! the page at the linked port (the kernel's own address).

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::RefCell;
use core::ptr;

use purebin_graph::Node;
use purebin_machine::{Kernel, clock};
use purebin_net::{Net, Sockets};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Generated, Tree};
use purebin_posix::process;
use purebin_run::Run;
use purebin_run::execution::State as ExecutionState;
use serde::Serialize;

/// The dashboard.
pub struct Dashboard {
    net: &'static Net,
    links: RefCell<Vec<(&'static str, u16)>>,
    /// The directory the program sees at `/state`.
    files: &'static Generated,
    /// Each run shown so far; its position is its id, and file
    /// `reads-<id>` in `files` what its last execution read.
    shown: RefCell<Vec<&'static Run>>,
}

/// The dashboard's port in its network namespace.
pub const PORT: u16 = 7000;

/// Starts the dashboard program on [`PORT`] in `net`, showing what the
/// kernel's goals need. To open it in a browser, make it
/// [`reachable_from_host`](Dashboard::reachable_from_host).
pub fn serve(k: &mut Kernel, net: &'static Net) -> &'static Dashboard {
    const _: () = assert!(PORT == 7000); // the argument below
    let p = k.process(
        purebin_machine::include_aligned!("../bin/dashboard"),
        &["dashboard", "7000"],
    );
    p.named("dashboard");
    k.serve(p); // runs for as long as the kernel does
    // All it sees: its state and each run's reads, made at each open.
    let state = Generated::new();
    let dash: &'static Dashboard = Box::leak(Box::new(Dashboard {
        net,
        links: RefCell::default(),
        files: state,
        shown: RefCell::default(),
    }));
    state.file("state.json", move || dash.state());
    let fds = Fds::new(p);
    let files = Files::new(fds, Tree::empty());
    files.mount("/state", state);
    Sockets::new(net, fds).register(p);
    process::rust_tokio(p, fds); // hyper's server
    purebin_machine::syscalls!(p, {
        // Sockets' flags (tokio's are non-blocking); a panic message goes
        // to stderr.
        FCNTL          => fds.fcntl(),

        OPENAT         => files.openat(),
    });
    dash
}

impl Dashboard {
    /// Makes it reachable from the host at the kernel's own address, which
    /// xtask prints (`[xtask] dashboard (port 7000) →
    /// http://devserver-host.local:7000/`).
    pub fn reachable_from_host(&self) -> &Self {
        // The record needs a literal, the same number as PORT.
        const _: () = assert!(PORT == 7000);
        self.net
            .reachable_from_host(purebin_net::host_port!(7000, "dashboard"));
        self
    }

    /// Links to the page served on `port` in the same `Net`, labelled
    /// `label` (the file tree program at `purebin_dashboard_files::PORT`,
    /// say).
    pub fn link(&self, label: &'static str, port: u16) -> &Self {
        self.links.borrow_mut().push((label, port));
        self
    }

    /// `/state/state.json`, the page's `/api/state`.
    fn state(&'static self) -> Vec<u8> {
        let mut needed = Vec::new();
        purebin_run::graph::needed(&mut |n| needed.push(n));
        // A step's parts are shown in it, not on their own, nested steps'
        // too.
        let mut parts = BTreeSet::new();
        for n in &needed {
            if let Some((_, p)) = n.group() {
                within(&p, &mut parts);
            }
        }
        let entries = needed
            .iter()
            .filter(|&&n| !parts.contains(&addr(n)))
            .filter_map(|&n| self.entry(n))
            .collect();
        let links = self
            .links
            .borrow()
            .iter()
            .map(|&(label, port)| Link { label, port })
            .collect();
        json(&State {
            uptime_ms: clock::uptime_ns() / 1_000_000,
            entries,
            links,
        })
    }

    /// `node` as an entry: a step as a group, a run as itself; else none.
    fn entry(&'static self, node: &'static dyn Node) -> Option<Entry> {
        if let Some((name, parts)) = node.group() {
            Some(Entry::Group(self.group(name, &parts)))
        } else {
            as_run(node).map(|r| Entry::Run(self.view(r)))
        }
    }

    /// The step `name` made of `parts`: its runs counted, nested steps'
    /// too, and shown in full its nested steps and its runs executing or
    /// failed, in order.
    fn group(&'static self, name: &'static str, parts: &[&'static dyn Node]) -> GroupView {
        let mut group = GroupView {
            name,
            runs: 0,
            executing: 0,
            waiting: 0,
            failed: 0,
            behind: 0,
            shown: Vec::new(),
        };
        for &part in parts {
            if let Some((name, parts)) = part.group() {
                let inner = self.group(name, &parts);
                group.runs += inner.runs;
                group.executing += inner.executing;
                group.waiting += inner.waiting;
                group.failed += inner.failed;
                group.behind += inner.behind;
                group.shown.push(Entry::Group(inner));
                continue;
            }
            let Some(r) = as_run(part) else { continue };
            group.runs += 1;
            let show = match r.last_execution().state {
                ExecutionState::Running => {
                    group.executing += 1;
                    true
                }
                _ if r.failed() => {
                    group.behind += 1;
                    false
                }
                ExecutionState::Waiting => {
                    group.waiting += 1;
                    false
                }
                ExecutionState::Exited(0) => false,
                ExecutionState::Exited(_) | ExecutionState::Aborted(_) => {
                    group.failed += 1;
                    true
                }
            };
            if show {
                group.shown.push(Entry::Run(self.view(r)));
            }
        }
        group
    }
}

/// Puts into `seen` each of `parts`, and the parts of those that are steps.
fn within(parts: &[&'static dyn Node], seen: &mut BTreeSet<usize>) {
    for &p in parts {
        if seen.insert(addr(p))
            && let Some((_, inner)) = p.group()
        {
            within(&inner, seen);
        }
    }
}

/// `node` as a run, if it is one.
fn as_run(node: &'static dyn Node) -> Option<&'static Run> {
    (node as &'static dyn Any).downcast_ref::<Run>()
}

/// Where `node` is: which node it is.
fn addr(node: &'static dyn Node) -> usize {
    node as *const dyn Node as *const () as usize
}

impl Dashboard {
    /// `r`'s id: its position among the runs shown so far. A run shown for
    /// the first time gets file `reads-<id>`: what its last execution read.
    fn id(&'static self, r: &'static Run) -> usize {
        if let Some(id) = self.shown.borrow().iter().position(|&s| ptr::eq(s, r)) {
            return id;
        }
        let id = self.shown.borrow().len();
        self.shown.borrow_mut().push(r);
        let name: &'static str = Box::leak(format!("reads-{id}").into_boxed_str());
        self.files.file(name, move || {
            json(&Reads {
                name: r.name(),
                label: r.label(),
                reads: r.last_reads(),
            })
        });
        id
    }

    /// What the page shows of `r`.
    fn view(&'static self, r: &'static Run) -> RunView {
        let run = r.last_execution();
        let status = match run.state {
            ExecutionState::Running => String::from("running"),
            _ if r.failed() => String::from("input failed"),
            ExecutionState::Waiting => String::from("waiting"),
            ExecutionState::Exited(code) => format!("exited ({code})"),
            ExecutionState::Aborted(why) => format!("aborted: {why} (retried)"),
        };
        let mut output = text(&run.terminal);
        if run.dropped > 0 {
            output = format!("[{} bytes before this not kept]\n{output}", run.dropped);
        }
        RunView {
            id: self.id(r),
            name: r.name(),
            label: r.label(),
            status,
            executions: r.executions(),
            note: format!("{} cancelled", r.cancels()),
            cause: run.cause.map(|(path, at_ms)| Cause {
                path: text(&path),
                at_ms,
            }),
            reads: r.last_reads_count(),
            cached: run.cached,
            duration_ms: run.started_ms.map(|s| {
                run.ended_ms
                    .unwrap_or_else(|| clock::uptime_ns() / 1_000_000)
                    - s
            }),
            output,
        }
    }
}

// What the page reads, as JSON.

/// `/api/state`.
#[derive(Serialize)]
struct State {
    uptime_ms: u64,
    /// What the goals need, in their order, inputs first.
    entries: Vec<Entry>,
    links: Vec<Link>,
}

/// A run, or a step made of runs, as the page shows it: `kind` says which.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Entry {
    Run(RunView),
    Group(GroupView),
}

/// A step made of runs ([`Node::group`]), and of steps.
#[derive(Serialize)]
struct GroupView {
    name: &'static str,
    runs: usize,
    executing: usize,
    waiting: usize,
    /// Exited nonzero, or aborted.
    failed: usize,
    /// Behind a failure: an input failed.
    behind: usize,
    /// Its nested steps, and its runs executing or failed.
    shown: Vec<Entry>,
}

/// A page in the same `Net`, at the page's host.
#[derive(Serialize)]
struct Link {
    label: &'static str,
    port: u16,
}

/// `/state/reads-<id>`: what a run's last execution read so far, a line
/// per path.
#[derive(Serialize)]
struct Reads {
    name: String,
    label: String,
    reads: Vec<String>,
}

#[derive(Serialize)]
struct RunView {
    /// Its id ([`Dashboard::id`]): its reads are `/state/reads-<id>`.
    id: usize,
    /// What it's called ([`Run::name`]).
    name: String,
    /// Its arguments, as a command line: what tells a tool's runs apart.
    label: String,
    /// `running`, `waiting`, `input failed` (behind a failure: it doesn't
    /// execute), `exited (code)` or `aborted: why (retried)` (whether it
    /// ran or was restored: [`cached`](Self::cached)).
    status: String,
    executions: u32,
    /// Cancelled executions.
    note: String,
    /// What made the last execution start: the path whose change
    /// cancelled the one before.
    cause: Option<Cause>,
    /// How many paths its last execution read so far (listed by
    /// `/state/reads-<id>`).
    reads: usize,
    /// Its last execution was restored from the cache.
    cached: bool,
    /// How long its last execution ran, or has run so far: `None` for one
    /// restored from the cache.
    duration_ms: Option<u64>,
    /// The last execution's terminal output (stdout and stderr).
    output: String,
}

#[derive(Serialize)]
struct Cause {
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
