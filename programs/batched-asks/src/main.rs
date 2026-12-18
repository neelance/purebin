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

use purebin_graph::{Node, Step};
use purebin_machine::{Failure, Kernel, Subsystem, println};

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
        let answered = !asked.is_empty();
        if answered {
            self.rounds.set(self.rounds.get() + 1);
        }
        for i in asked {
            self.answered[i].set(true);
        }
        answered
    }
    /// Asks are in flight: the kernel stays up for their answers.
    fn keeps_alive(&self) -> bool {
        let asked = self.asked.take();
        let any = !asked.is_empty();
        self.asked.set(asked);
        any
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
            return Step::Waits;
        }
        let mut asked = OUTSIDE.asked.take();
        asked.push(self.i);
        OUTSIDE.asked.set(asked);
        Step::Moved
    }
}

fn setup(_k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    purebin_machine::register_subsystem(&OUTSIDE);
    let asks: Vec<&'static Ask> = (0..ASKS)
        .map(|i| {
            &*Box::leak(Box::new(Ask {
                i,
                asked: Cell::new(false),
            }))
        })
        .collect();
    // Made in setup: it makes the kernel's evaluator, as a tool would.
    let all = purebin_run::until(asks.iter().map(|&a| a as &'static dyn Node).collect());
    async move {
        all.await;
        println!("{ASKS} asks answered in {} round(s); exit 0", OUTSIDE.rounds.get());
        Ok(())
    }
}
