//! Files fetched from the internet, pinned by hash: [`download`] (single
//! files and `.tar.gz` archives, fetched by a restricted curl), [`nix`]
//! (store paths and their closures from cache.nixos.org), and [`mirror`]
//! (a server's immutable files over plain HTTP in a `Net`, cached by URL).

#![no_std]

extern crate alloc;

pub mod download;
pub mod mirror;
pub mod nix;
