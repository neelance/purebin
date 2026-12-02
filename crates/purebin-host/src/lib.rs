//! The host: directories shared over 9P (`host_dir!`, [`Host`]) and the
//! action cache ([`cache`]), both through a 9P2000.L client (`p9`).

#![no_std]

extern crate alloc;

/// The machine, for this crate's macros (`$crate::__machine::record!`):
/// they work in crates that don't name it.
#[doc(hidden)]
pub use purebin_machine as __machine;

pub mod cache;
mod dir;
mod p9;

pub use dir::{Host, HostDir};
