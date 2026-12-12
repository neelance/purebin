//! Kernel for asks sent together: 20 nodes, each asking the outside once
//! (a stand-in for the action cache's lookups) and waiting for the answer.
//! A subsystem answers whatever was asked when the devices are polled. The
//! steps that ask are taken one after another before the devices are
//! polled, so the asks go in one round, not one each. No program. See
//! NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::Cell;

use purebin_graph::{ExitCode, Node, Step};
use purebin_machine::{Kernel, Subsystem, println};

purebin_machine::entry!(setup);

const ASKS: usize = 20;

/// The asks not answered yet (by index), each one's answer, and how many
/// device polls answered something.
struct Outside {
    asked: Cell<Vec<usize>>,
    answered: [Cell<bool>; ASKS],
    rounds: Cell<u32>,
}

// SAFETY: the kernel lock: the kernel never runs concurrently with itself.
unsafe impl Sync for Outside {}

static OUTSIDE: Outside = Outside {
    asked: Cell::new(Vec::new()),
    answered: [const { Cell::new(false) }; ASKS],
    rounds: Cell::new(0),
};

/// Answers every ask made since the last poll, a round.
impl Subsystem for Outside {
    fn poll(&self) -> bool {
        let asked = self.asked.take();
        if !asked.is_empty() {
            self.rounds.set(self.rounds.get() + 1);
        }
        for i in asked {
            self.answered[i].set(true);
        }
        false // no thread to wake
    }
}

/// Node `i` asks once and is ready once answered.
struct Ask {
    i: usize,
    asked: Cell<bool>,
}

impl Node for Ask {
    fn ready(&self) -> bool {
        OUTSIDE.answered[self.i].get()
    }
    fn advance(&self) -> Step {
        if self.asked.replace(true) {
            return Step::WaitsOutside;
        }
        let mut asked = OUTSIDE.asked.take();
        asked.push(self.i);
        OUTSIDE.asked.set(asked);
        Step::Moved
    }
}

/// Exit status 0 once every ask is answered.
struct All(Vec<&'static Ask>);

impl Node for All {
    fn ready(&self) -> bool {
        self.0.iter().all(|a| a.ready())
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for a in &self.0 {
            each(*a);
        }
    }
}

impl ExitCode for All {
    fn status(&self) -> Option<u32> {
        self.ready().then_some(0)
    }
}

fn setup(_k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    purebin_machine::register_subsystem(&OUTSIDE);
    let asks: Vec<&'static Ask> = (0..ASKS)
        .map(|i| {
            &*Box::leak(Box::new(Ask {
                i,
                asked: Cell::new(false),
            }))
        })
        .collect();
    let all: &'static All = Box::leak(Box::new(All(asks)));
    // Made in setup: it makes the kernel's evaluator, as a tool would.
    let all = purebin_run::wait(all);
    async move {
        let status = all.await;
        println!(
            "{ASKS} asks answered in {} round(s); exit {status}",
            OUTSIDE.rounds.get()
        );
        status
    }
}
