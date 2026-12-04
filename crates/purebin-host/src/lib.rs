//! The host: directories shared over 9P (`host_dir!`, [`Host`]: trees
//! xtask hashes, through a 9P2000.L client, `p9`) and the action cache ([`cache`], a remote
//! cache through a proxy program, `remote`).

#![no_std]

extern crate alloc;

pub mod cache;
mod dir;
mod p9;
#[doc(hidden)]
pub mod remote;

pub use dir::{Host, HostDir};
