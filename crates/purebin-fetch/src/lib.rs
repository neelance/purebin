//! Files fetched from the internet, pinned by hash: [`download`] (single
//! files and `.tar.gz` archives, fetched by a restricted curl) and [`nix`]
//! (store paths and their closures from cache.nixos.org).

#![no_std]

extern crate alloc;

pub mod download;
pub mod nix;
