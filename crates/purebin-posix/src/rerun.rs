//! Re-running a program when what it read has changed.
//!
//! ```ignore
//! let reads = files.track(app);                   // what the program sees of `app`
//! sys::rerun::when_changed(server, &[reads]);
//! ```
//!
//! Whenever the CPU is idle (every thread blocked, or the program exited),
//! the program's [`Reads`] are checked again; if any path would now look
//! different, the reads are cleared and the program restarts
//! ([`Program::restart`]), recording its reads afresh. This works the same
//! for a program that exits (a build step: run again when its inputs
//! change) and one that keeps running (a server: restarted). The kernel
//! keeps running after every program has exited, waiting for changes.
//!
//! Shortcut: changes are noticed only while the CPU is idle, checked every
//! [`IDLE_POLL_NS`](purebin::kernel::IDLE_POLL_NS) by re-reading what was read.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::kernel::{Program, Subsystem};
use crate::fs::Reads;

/// A rule: restart a program when its reads changed.
pub struct Rerun {
    program: &'static Program,
    reads: Vec<&'static Reads>,
    restarts: Cell<u32>,
    /// The path whose change caused the last restart, and when (ms since boot).
    last: RefCell<Option<(Vec<u8>, u64)>>,
}

/// Restarts `program` whenever any of `reads` (from
/// [`Files::track`](crate::fs::Files::track) in its `Files`) changed.
pub fn when_changed(program: &'static Program, reads: &[&'static Reads]) -> &'static Rerun {
    let rule: &'static Rerun = Box::leak(Box::new(Rerun { program, reads: reads.to_vec(), restarts: Cell::new(0), last: RefCell::new(None) }));
    purebin::kernel::register_subsystem(rule);
    rule
}

impl Rerun {
    /// How many times the program was restarted by this rule.
    pub fn restarts(&self) -> u32 {
        self.restarts.get()
    }

    /// The program the rule restarts.
    pub fn program(&self) -> &'static Program {
        self.program
    }

    /// The reads the rule watches.
    pub fn reads(&self) -> &[&'static Reads] {
        &self.reads
    }

    /// The path whose change caused the last restart, and when (ms since boot).
    pub fn last_restart(&self) -> Option<(Vec<u8>, u64)> {
        self.last.borrow().clone()
    }
}

impl Subsystem for Rerun {
    fn idle(&self) -> bool {
        let Some(path) = self.reads.iter().find_map(|r| r.changed()) else { return false };
        purebin::klog!("[{}] {} changed: restarting", self.program.name(), core::str::from_utf8(&path).unwrap_or("?"));
        for r in &self.reads {
            r.clear();
        }
        self.restarts.set(self.restarts.get() + 1);
        *self.last.borrow_mut() = Some((path, purebin::clock::uptime_ns() / 1_000_000));
        self.program.restart();
        true
    }

    fn keeps_alive(&self) -> bool {
        // What the program read may change from outside (a host directory,
        // the harness): it then runs again. The kernel watches until stopped.
        true
    }

    fn summary(&self) {
        let paths: usize = self.reads.iter().map(|r| r.len()).sum();
        purebin::klog!("  rerun {}: restarted {} times; last run read {paths} paths", self.program.name(), self.restarts.get());
    }
}

/// A rule that (re)runs a program, as the dashboard
/// ([`purebin_dashboard`](purebin_dashboard)) shows it: a [`Rerun`], or a
/// cached action ([`purebin_host::cache`](purebin_host::cache)).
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
