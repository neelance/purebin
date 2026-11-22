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
//! [`IDLE_POLL_NS`](crate::kernel::IDLE_POLL_NS) by re-reading what was read.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::Cell;

use crate::kernel::{Program, Subsystem};
use crate::sys::fs::Reads;

/// A rule: restart a program when its reads changed.
pub struct Rerun {
    program: &'static Program,
    reads: Vec<&'static Reads>,
    restarts: Cell<u32>,
}

/// Restarts `program` whenever any of `reads` (from
/// [`Files::track`](crate::sys::fs::Files::track) in its `Files`) changed.
pub fn when_changed(program: &'static Program, reads: &[&'static Reads]) -> &'static Rerun {
    let rule: &'static Rerun = Box::leak(Box::new(Rerun { program, reads: reads.to_vec(), restarts: Cell::new(0) }));
    crate::kernel::register_subsystem(rule);
    rule
}

impl Rerun {
    /// How many times the program was restarted by this rule.
    pub fn restarts(&self) -> u32 {
        self.restarts.get()
    }
}

impl Subsystem for Rerun {
    fn idle(&self) -> bool {
        let Some(path) = self.reads.iter().find_map(|r| r.changed()) else { return false };
        crate::klog!("[{}] {} changed: restarting", self.program.name(), core::str::from_utf8(&path).unwrap_or("?"));
        for r in &self.reads {
            r.clear();
        }
        self.restarts.set(self.restarts.get() + 1);
        self.program.restart();
        true
    }

    fn keeps_alive(&self) -> bool {
        true
    }

    fn summary(&self) {
        let paths: usize = self.reads.iter().map(|r| r.len()).sum();
        crate::klog!("  rerun {}: restarted {} times; last run read {paths} paths", self.program.name(), self.restarts.get());
    }
}
