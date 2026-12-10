//! The idle duty's decisions, as pure functions of what it sees at one
//! moment. While no thread can run on its core, the core with the idle
//! duty (`purebin_machine`'s `thread::idle_duty`, under the kernel lock)
//! lets the subsystems act (a graph step, the action cache's rounds) and
//! decides whether the kernel goes on. Here is when they act ([`Pace`]),
//! when the duty looks again, and whether the kernel ends ([`decide`]):
//! one rule for both cases, threads running on other cores or none. Tested
//! on the host with `cargo test -p purebin-duty`.
//!
//! The subsystems act when something they may act on happened (an event:
//! a process ended, a device poll woke a thread), again while their work
//! does something, and at least every [`IDLE_POLL_NS`]. What they wait for
//! comes as an event, so once they found nothing they rest until one
//! comes. The rest depends on whether threads run on other cores
//! ([`View::elsewhere`]), whose syscalls need the kernel lock the
//! subsystems' work holds:
//!
//! - **None does:** the subsystems act in a batch, again and again while
//!   they do something ([`BATCH_NS`]), so what they queue for the outside
//!   goes in one round. They don't act while a thread's deadline is near
//!   ([`IDLE_SOON_NS`]: a program sleeping briefly isn't idle), and a
//!   thread a device woke runs before they act.
//! - **Some do:** one step at a time, a pause after one that did something
//!   ([`STEP_PAUSE_NS`]), and after one that found nothing, events wait
//!   until three times as long as it took has passed: a step over a big
//!   graph, asked at every packet of a transfer, would otherwise hold the
//!   lock most of the time.

#![cfg_attr(not(test), no_std)]

/// How often (ns) the subsystems are asked to act with nothing having
/// happened, and how long the duty waits at most.
pub const IDLE_POLL_NS: u64 = 100_000_000;

/// While threads run on other cores, how long (ns) the duty waits after
/// the subsystems' work did something before it asks them again: those
/// threads' syscalls get the kernel lock meanwhile.
pub const STEP_PAUSE_NS: u64 = 2_000_000;

/// A deadline closer than this (ns) is just waited for while no thread
/// runs, without the subsystems acting: a program sleeping briefly isn't
/// idle.
pub const IDLE_SOON_NS: u64 = 10_000_000;

/// The longest (ns) the subsystems act in a row while no thread runs, so
/// what they queue for the outside (the action cache's lookups) goes in
/// one round, not a round per step, before the devices are polled.
pub const BATCH_NS: u64 = 20_000_000;

/// The threads as the core with the idle duty sees them at one moment (all
/// read under one hold of the scheduler's lock): what decides whether the
/// kernel goes on is never put together from moments apart.
#[derive(Clone, Copy, Debug, Default)]
pub struct View {
    /// The earliest deadline (ns since boot) of a blocked thread.
    pub earliest: Option<u64>,
    /// That of the threads this core ran last, whose deadlines it sees to.
    pub mine: Option<u64>,
    /// Another core runs a thread.
    pub elsewhere: bool,
    /// A thread is runnable (a core is waking to take it).
    pub runnable: bool,
    /// A thread that isn't a helper's waits for the host (a helper's
    /// subsystem says if it expects work).
    pub program_waits_for_host: bool,
}

/// When the subsystems last acted and what came of it: what decides when
/// they act again. Events are counted by the machine; `events` below is
/// that count.
#[derive(Clone, Copy, Debug)]
pub struct Pace {
    /// The count of events when they last acted (`u64::MAX`: never).
    seen: u64,
    /// When (ns since boot) they last acted.
    last: u64,
    /// Their last action did something: they go on.
    more: bool,
    /// While threads run on other cores, events wait until this (ns since
    /// boot) after a step that found nothing.
    rested: u64,
}

impl Pace {
    /// They never acted: they're due at once.
    pub const fn new() -> Self {
        Pace {
            seen: u64::MAX,
            last: 0,
            more: false,
            rested: 0,
        }
    }

    /// True if they should act at `now`, with `events` counted, as `v`
    /// shows the threads: [`IDLE_POLL_NS`] passed since they last acted,
    /// or
    /// - while threads run elsewhere: their last step did something, or an
    ///   event came since it and its rest is over;
    /// - while none does: they haven't settled ([`Pace::settled`]) and no
    ///   thread's deadline is within [`IDLE_SOON_NS`].
    pub fn due(&self, now: u64, events: u64, v: &View) -> bool {
        if now >= self.last + IDLE_POLL_NS {
            return true;
        }
        if v.elsewhere {
            self.more || (events != self.seen && now >= self.rested)
        } else {
            !self.settled(events) && v.earliest.is_none_or(|d| d > now + IDLE_SOON_NS)
        }
    }

    /// They acted from `now` to `end` and did something or not; `events`
    /// were counted before their last step. One that found nothing rests
    /// (while threads run elsewhere) three times as long as it took.
    pub fn acted(&mut self, now: u64, end: u64, events: u64, did: bool) {
        self.seen = events;
        self.last = now;
        self.more = did;
        if !did {
            self.rested = end + 2 * (end - now);
        }
    }

    /// Until when (ns since boot) they act again and again from `now`
    /// while their work does something, before the devices are polled: up
    /// to [`BATCH_NS`] and not past a thread's deadline, or just once while
    /// threads run elsewhere (their syscalls, and the devices, wait for
    /// the kernel lock meanwhile).
    pub fn batch_end(now: u64, v: &View) -> u64 {
        if v.elsewhere {
            return now;
        }
        v.earliest.map_or(now + BATCH_NS, |d| d.min(now + BATCH_NS))
    }

    /// True if they found nothing when they last acted and no event came
    /// since: asked again, they'd find nothing again.
    pub fn settled(&self, events: u64) -> bool {
        !self.more && events == self.seen
    }

    /// When (ns since boot) they're due next if nothing comes: what
    /// [`Pace::due`] says, as a time. While threads run elsewhere, after a
    /// pause while they have work, or their rest with an event waiting.
    /// While none does, at once while they have work, or with an event
    /// waiting unless a deadline is near. Else [`IDLE_POLL_NS`] after they
    /// last acted.
    pub fn next(&self, now: u64, events: u64, v: &View) -> u64 {
        let poll = self.last + IDLE_POLL_NS;
        if v.elsewhere {
            if self.more {
                now + STEP_PAUSE_NS
            } else if events != self.seen {
                self.rested.max(now)
            } else {
                poll
            }
        } else if !self.settled(events) && v.earliest.is_none_or(|d| d > now + IDLE_SOON_NS) {
            now
        } else {
            poll
        }
    }
}

impl Default for Pace {
    fn default() -> Self {
        Pace::new()
    }
}

/// What the idle duty does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    /// Waits until then (ns since boot), or until something comes.
    Wait(u64),
    /// Nothing can happen any more: the kernel ends (with its exit code,
    /// or reporting a deadlock).
    Finish,
}

/// The one place the kernel decides to go on or end, from one [`View`] at
/// `now`, the subsystems' [`Pace`] with `events` counted, and whether a
/// subsystem expects work from outside (`kept_alive`). It goes on while a
/// thread runs on another core or is runnable, a thread waits for the
/// host, a subsystem expects work, the subsystems haven't settled, or a
/// thread has a deadline. It waits for the earlier of its own threads'
/// deadline and the subsystems' next turn.
pub fn decide(v: &View, now: u64, pace: &Pace, events: u64, kept_alive: bool) -> Then {
    let live = v.elsewhere
        || v.runnable
        || v.program_waits_for_host
        || kept_alive
        || !pace.settled(events);
    if v.earliest.is_none() && !live {
        return Then::Finish;
    }
    let next = pace.next(now, events, v);
    Then::Wait(v.mine.map_or(next, |d| d.min(next)))
}

#[cfg(test)]
mod tests;
