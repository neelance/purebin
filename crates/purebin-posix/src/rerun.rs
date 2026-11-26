//! Re-running a program when what it read has changed.
//!
//! ```ignore
//! files.mount("/app", app);                       // a Source or a host directory: an input
//! sys::rerun::when_changed(server, files);        // what it read of its inputs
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
//! A run the kernel aborted ([`Program::abort`]: it couldn't give the run
//! an input) is started again after a backoff ([`Runs::retry_due`]).
//!
//! Shortcut: changes are noticed only while the CPU is idle, checked every
//! [`IDLE_POLL_NS`](purebin::kernel::IDLE_POLL_NS) by re-reading what was read.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;

use purebin::kernel::{Program, Subsystem};
use crate::fs::{Files, Reads};
use crate::run::{Run, Runs};

/// A rule: restart a program when its reads changed.
pub struct Rerun {
    program: &'static Program,
    reads: Vec<&'static Reads>,
    restarts: Cell<u32>,
    runs: &'static Runs,
}

/// Restarts `program` whenever what it read of its inputs changed: the
/// tracked mounts of `files`, its `Files` ([`Files::inputs`]; mount them
/// first).
pub fn when_changed(program: &'static Program, files: &Files) -> &'static Rerun {
    let rule: &'static Rerun = Box::leak(Box::new(Rerun { program, reads: files.inputs(), restarts: Cell::new(0), runs: Runs::new(program) }));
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

}

impl Subsystem for Rerun {
    fn idle(&self) -> bool {
        match self.reads.iter().find_map(|r| r.changed()) {
            Some(path) => {
                purebin::klog!("[{}] {} changed: restarting", self.program.name(), core::str::from_utf8(&path).unwrap_or("?"));
                self.runs.caused_by(path);
            }
            None if self.runs.retry_due() => purebin::klog!("[{}] retrying the aborted run", self.program.name()),
            None => return false,
        }
        for r in &self.reads {
            r.clear();
        }
        self.restarts.set(self.restarts.get() + 1);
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
    /// The program's last run: one that happened, or one restored from
    /// the action cache.
    fn last_run(&self) -> Run;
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
    fn last_run(&self) -> Run {
        self.runs.last()
    }
    fn reads(&self) -> &[&'static Reads] {
        Rerun::reads(self)
    }
}
