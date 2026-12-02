//! A web dashboard: tools' runs (what each read, what made it execute
//! again, the terminal output of its last execution), and
//! links to other pages in the same `Net`, such as the file tree
//! (`purebin_dashboard_files`).
//!
//! ```ignore
//! let dash = purebin_dashboard::serve(k, net);        // a program, port 7000 in `net`
//! dash.run(npm).run(server);
//! let tree = purebin_dashboard_files::serve(k, net);  // a program, port 7001
//! tree.show("/node_modules", npm);          // browsable, read-only
//! dash.link("Files", purebin_dashboard_files::PORT);
//! dash.reachable_from_host();                           // reachable from the Mac (xtask prints where)
//! tree.reachable_from_host();
//! ```
//!
//! It's a program (`bin/dashboard`, from `user/`: Rust std, static) with
//! its own syscall table, like the file tree. It sees only
//! what the harness hands it, as one file: `/state/state.json`, made by
//! the kernel each time it's opened ([`purebin_posix::fs::Generated`]). Its page
//! (one HTML file with a little JavaScript, no external assets) asks for
//! `/api/state`, that file, once a second.
//!
//! Each run is shown with its last execution ([`Run::last_execution`]: one
//! that happened, or one restored from the action cache): its state, what
//! started it, its terminal output. Nothing else about it is asked for.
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

use purebin_machine::Kernel;
use purebin_net::{Net, Sockets};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Generated, Tree};
use purebin_posix::run::Run;
use purebin_posix::run::execution::State as ExecutionState;
use serde::Serialize;

/// The dashboard (see the [module docs](self)).
pub struct Dashboard {
    net: &'static Net,
    runs: RefCell<Vec<&'static Run>>,
    links: RefCell<Vec<(&'static str, u16)>>,
}

/// The dashboard's port in its network namespace.
pub const PORT: u16 = 7000;

/// Starts the dashboard program on [`PORT`] in `net`, showing nothing
/// until [`Dashboard::run`] and the rest. To open it in a browser:
/// [`reachable_from_host`](Dashboard::reachable_from_host).
pub fn serve(k: &mut Kernel, net: &'static Net) -> &'static Dashboard {
    const _: () = assert!(PORT == 7000); // the argument below
    let p = k.process(purebin_machine::include_aligned!("../bin/dashboard"), &["dashboard", "7000"]);
    p.named("dashboard");
    k.serve(p); // runs for as long as the kernel does
    let dash: &'static Dashboard = Box::leak(Box::new(Dashboard {
        net,
        runs: RefCell::default(),
        links: RefCell::default(),
    }));
    // All it sees: its state, made at each open.
    let state = Generated::new();
    state.file("state.json", move || dash.state());
    let fds = Fds::new(p);
    let files = Files::new(fds, Tree::empty());
    files.mount("/state", state);
    Sockets::new(net, fds).register(p);
    purebin_machine::syscalls!(p, {
        // Rust's runtime and musl: memory, the main thread, signals.
        BRK               => purebin_posix::mem::brk,
        MMAP              => purebin_posix::mem::mmap,
        MUNMAP            => purebin_posix::mem::munmap,
        MREMAP            => purebin_posix::mem::mremap_copy, // realloc of a large response
        MPROTECT          => purebin_posix::ignore,
        SET_TID_ADDRESS   => purebin_posix::process::set_tid_address,
        RT_SIGACTION      => purebin_posix::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => purebin_posix::signal::rt_sigprocmask_ignore,
        SIGALTSTACK       => purebin_posix::signal::sigaltstack_ignore,
        PPOLL             => purebin_posix::console::ppoll_none_ready, // std checks stdin/out/err are open
        EXIT_GROUP        => purebin_posix::process::exit,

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


    /// Shows `run` (a tool's run: npm's install, a server): its
    /// executions and cache hits, what made it run again, what its last
    /// execution read (so far, while it runs), and its terminal output
    /// (one the cache had, too).
    pub fn run(&self, run: &'static Run) -> &Self {
        self.runs.borrow_mut().push(run);
        self
    }

    /// Links to the page served on `port` in the same `Net` (e.g. the
    /// file tree program, `purebin_dashboard_files::PORT`), labelled `label`.
    pub fn link(&self, label: &'static str, port: u16) -> &Self {
        self.links.borrow_mut().push((label, port));
        self
    }

    /// `/state/state.json` (the page's `/api/state`): the runs and links.
    fn state(&self) -> Vec<u8> {
        let runs = self
            .runs
            .borrow()
            .iter()
            .map(|r| {
                let run = r.last_execution();
                let mut status = match run.state {
                    ExecutionState::Waiting => String::from("waiting"),
                    ExecutionState::Running => String::from("running"),
                    ExecutionState::Exited(code) => format!("exited ({code})"),
                    ExecutionState::Aborted(why) => format!("aborted: {why} (retried)"),
                };
                if run.cached {
                    status += ", from the cache";
                }
                let mut output = text(&run.terminal);
                if run.dropped > 0 {
                    output = format!("[{} bytes before this not kept]\n{output}", run.dropped);
                }
                RunView {
                    tool: r.tool_name(),
                    status,
                    executions: r.executions(),
                    note: format!("{} cache hits, {} cancelled", r.hits(), r.cancels()),
                    cause: run.cause.map(|(path, at_ms)| Cause { path: text(&path), at_ms }),
                    reads: r.last_reads(),
                    output,
                }
            })
            .collect();
        let links = self.links.borrow().iter().map(|&(label, port)| Link { label, port }).collect();
        json(&State { uptime_ms: purebin_machine::clock::uptime_ns() / 1_000_000, runs, links })
    }

}

// What the page reads, as JSON.

/// `/api/state`.
#[derive(Serialize)]
struct State {
    uptime_ms: u64,
    runs: Vec<RunView>,
    links: Vec<Link>,
}

/// A page in the same `Net`, at the page's host.
#[derive(Serialize)]
struct Link {
    label: &'static str,
    port: u16,
}

#[derive(Serialize)]
struct RunView {
    /// Its tool's name.
    tool: &'static str,
    /// `running`, `waiting`, `exited (code)` or `aborted: why (retried)`.
    status: String,
    executions: u32,
    /// Cache hits and cancelled executions.
    note: String,
    /// What made the last execution start: the path whose change
    /// cancelled the one before.
    cause: Option<Cause>,
    /// What its last execution read (so far), a line per path.
    reads: Vec<String>,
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
