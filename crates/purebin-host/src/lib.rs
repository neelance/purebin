//! The host: directories shared over 9P (`host_dir!`, [`Host`]) and the
//! action cache ([`cache`]), both through a 9P2000.L client (`p9`).

#![no_std]

extern crate alloc;

pub mod cache;
mod dir;
mod p9;

pub use dir::{Host, HostDir};
