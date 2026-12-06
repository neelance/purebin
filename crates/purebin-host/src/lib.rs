//! The host's directories ([`host_dir!`], [`Host`]): trees xtask hashes,
//! read over 9P2000.L.

#![no_std]

extern crate alloc;

mod dir;
mod p9;

pub use dir::{Host, HostDir};
