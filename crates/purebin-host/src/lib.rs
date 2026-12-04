//! The host's directories, shared over 9P (`host_dir!`, [`Host`]: trees
//! xtask hashes, through a 9P2000.L client, `p9`).

#![no_std]

extern crate alloc;

mod dir;
mod p9;

pub use dir::{Host, HostDir};
