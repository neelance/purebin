//! Which pages the clones of a stopped process write
//! ([`Stopped`](crate::process::Stopped)), so a clone copies them all at
//! its first write instead of one fault at a time.
//!
//! Clones of one process go on from the same point and write mostly the
//! same pages: a Node startup's heap, thousands of pages. Copied on
//! demand, each is a fault, and once the clone's threads run on several
//! cores, each group of them interrupts those cores (`mmu::copy_on_write`).
//!
//! The first [`LEARNED_FROM`] clones copy on demand and count what they
//! copied here. What half of them copied is then known for good, and a
//! clone made later starts with it. A page known but not written costs a
//! copy, one written but not known a fault, as before.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::lock::Locked;

/// How many clones have ended when what they copied is taken as known.
const LEARNED_FROM: u32 = 8;

/// Pages of 2 MiB of addresses, a bit each.
pub(crate) type Bits = [u64; 8];

/// The pages known, by the 2 MiB they are in (its first address).
pub(crate) type Pages = Vec<(usize, Bits)>;

/// What the clones of one process copied. Held by its space and by the
/// clones that count.
pub(crate) struct Written(Locked<State>);

enum State {
    Learning {
        /// Clones that count here, and how many of them ended.
        started: u32,
        ended: u32,
        /// How many of them copied each page, per 2 MiB.
        copied: BTreeMap<usize, Box<[u8; 512]>>,
    },
    Known(Arc<Pages>),
}

/// What a new clone does with its copies.
pub(crate) enum Clone {
    /// Counts them.
    Counts(Arc<Written>),
    /// Makes these at its first.
    Knows(Arc<Pages>),
}

impl Written {
    pub(crate) fn new() -> Arc<Written> {
        Arc::new(Written(Locked::new(State::Learning {
            started: 0,
            ended: 0,
            copied: BTreeMap::new(),
        })))
    }

    /// For a new clone.
    pub(crate) fn clone_made(self: &Arc<Self>) -> Clone {
        match &mut *self.0.lock() {
            State::Learning { started, .. } => {
                *started += 1;
                Clone::Counts(self.clone())
            }
            State::Known(pages) => Clone::Knows(pages.clone()),
        }
    }

    /// A clone that counts copied the pages `which` of the 2 MiB at `base`.
    pub(crate) fn copied(&self, base: usize, which: &Bits) {
        if let State::Learning { copied, .. } = &mut *self.0.lock() {
            let counts = copied.entry(base).or_insert_with(|| Box::new([0; 512]));
            for (i, n) in counts.iter_mut().enumerate() {
                if has(which, i) {
                    *n = n.saturating_add(1);
                }
            }
        }
    }

    /// A clone that counts ended.
    pub(crate) fn clone_ended(&self) {
        let mut state = self.0.lock();
        let State::Learning { started, ended, copied } = &mut *state else {
            return;
        };
        *ended += 1;
        if *ended < LEARNED_FROM {
            return;
        }
        let half = started.div_ceil(2);
        let pages = copied
            .iter()
            .map(|(&base, counts)| (base, bits((0..512).filter(|&i| u32::from(counts[i]) >= half))))
            .filter(|(_, which)| *which != [0; 8])
            .collect();
        *state = State::Known(Arc::new(pages));
    }
}

/// True if page `i` is in `which`.
pub(crate) fn has(which: &Bits, i: usize) -> bool {
    which[i / 64] & 1 << (i % 64) != 0
}

/// The pages `pages`.
pub(crate) fn bits(pages: impl Iterator<Item = usize>) -> Bits {
    let mut which = [0; 8];
    for i in pages {
        which[i / 64] |= 1 << (i % 64);
    }
    which
}
