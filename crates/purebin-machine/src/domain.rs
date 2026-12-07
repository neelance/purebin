//! Domains: groups of processes, each with process and thread ids of its
//! own. A process that kernel code starts ([`Program::spawn`], e.g. a
//! tool's execution in `purebin_run`, or [`Snapshot::resume`]) begins a
//! domain; the processes it starts (`fork`, `vfork`, `posix_spawn`) join
//! it. The processes `setup` makes share the default domain.
//!
//! A domain's ids count from 1, so a process started by kernel code is
//! pid 1 and its children follow, whatever else the kernel runs: what an
//! execution sees doesn't depend on how many ran before it or beside it.
//! A resumed snapshot keeps its pid and thread ids, and its domain goes on
//! counting where the snapshot's left off.
//!
//! Processes of different domains share nothing the harness didn't give
//! them both (files, a `purebin_net::Net`, the graph). A domain's slot is
//! reused once its last process is released.
//!
//! [`Program::spawn`]: crate::Program::spawn
//! [`Snapshot::resume`]: crate::process::Snapshot::resume
use core::fmt;

use crate::kernel::get;

/// A domain ([module docs](self)).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Domain(u32);

impl Domain {
    /// The processes `setup` makes.
    pub const DEFAULT: Domain = Domain(0);
}

#[derive(Clone, Copy)]
pub(crate) struct DomainState {
    /// The next process or thread id.
    next_id: u64,
    /// Its processes that aren't released. The slot is free at 0.
    processes: u32,
    /// Which domain it is in reports: the domains made before it, plus 1.
    serial: u64,
}

impl DomainState {
    pub(crate) const DEFAULT: DomainState = DomainState {
        next_id: 1,
        processes: 0,
        serial: 0,
    };
}

fn state(d: Domain) -> &'static mut DomainState {
    let k = get();
    match d.0 {
        0 => &mut k.default_domain,
        i => k.domains.get_mut(i as usize - 1).expect("a domain"),
    }
}

/// A new domain, empty until a process joins it ([`join`]), with ids from
/// `first_id`.
pub(crate) fn new(first_id: u64) -> Domain {
    let k = get();
    k.domains_made += 1;
    let fresh = DomainState {
        next_id: first_id,
        processes: 0,
        serial: k.domains_made,
    };
    let free = k.domains.as_slice().iter().position(|s| s.processes == 0);
    let i = match free {
        Some(i) => {
            *k.domains.get_mut(i).unwrap() = fresh;
            i
        }
        None => k.domains.grow(fresh),
    };
    Domain(i as u32 + 1)
}

/// A new process or thread id in `d`.
pub(crate) fn new_id(d: Domain) -> u64 {
    let s = state(d);
    s.next_id += 1;
    s.next_id - 1
}

/// The id `d` gives next.
pub(crate) fn next_id(d: Domain) -> u64 {
    state(d).next_id
}

/// `d` gives `id` next (a resumed snapshot's domain).
pub(crate) fn set_next_id(d: Domain, id: u64) {
    state(d).next_id = id;
}

/// A process joins `d`.
pub(crate) fn join(d: Domain) {
    state(d).processes += 1;
}

/// A process of `d` was released: the last one frees its slot.
pub(crate) fn leave(d: Domain) {
    let s = state(d);
    s.processes -= 1;
}

/// Thread `tid` of a process in domain `d`, for reports: `t2`, or `d3 t2`
/// outside the default domain.
pub(crate) struct Tid(pub Domain, pub u64);

impl fmt::Display for Tid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Domain::DEFAULT => write!(f, "t{}", self.1),
            d => write!(f, "d{} t{}", state(d).serial, self.1),
        }
    }
}
