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
//! an input) is started again after a backoff ([`Runs::due`]).
//!
//! Shortcut: changes are noticed only while the CPU is idle, checked every
//! [`IDLE_POLL_NS`](purebin::kernel::IDLE_POLL_NS) by re-reading what was read.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;

use purebin::kernel::{Node, Program, Subsystem};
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
    purebin::kernel::goal(rule); // kept current: the program runs again when needed
    purebin::kernel::register_subsystem(rule); // its summary line
    rule
}

/// A goal (`docs/DEMAND.md`): the program's last run is current while
/// nothing it read changed.
impl Node for Rerun {
    fn current(&self) -> bool {
        !self.runs.due(&self.reads)
    }

    /// Something it read changed (or an aborted run's retry is due): run
    /// it again.
    fn advance(&self) -> bool {
        self.restarts.set(self.restarts.get() + 1);
        self.program.restart();
        true
    }

    /// What the program read may change from outside (a host directory,
    /// the harness): it then runs again. The kernel watches until stopped.
    fn waits_outside(&self) -> bool {
        true
    }
}

impl Subsystem for Rerun {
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
        self.program
    }
    fn restarts(&self) -> u32 {
        self.restarts.get()
    }
    fn last_run(&self) -> Run {
        self.runs.last()
    }
    fn reads(&self) -> &[&'static Reads] {
        &self.reads
    }
}
