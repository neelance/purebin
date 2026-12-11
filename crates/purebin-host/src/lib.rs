//! The host's directories as inputs: [`Host`], a variable holding the
//! trees of a directory on the Mac that [`host_dir!`] declares. xtask
//! hashes the directory and serves its trees to the kernel (`link`).
//!
//! ```ignore
//! let app = purebin_host::Host::new(purebin_host::host_dir!("../../../example/app"));
//! files.mount("/app", app);                // or a tool's run's input
//! ```
//!
//! [`host_dir!`](crate::host_dir) declares the directory in the harness:
//! its path, relative to the current file, goes into the kernel image's
//! `.purebin_host_dirs` section, where xtask reads it to serve the
//! directory. Nothing else decides what a kernel sees of the host.
//!
//! With a list command (`host_dir!(path, list = [..], ..)`) the directory
//! has only the files the command prints. xtask runs it on the host, in
//! the directory, as it runs a kernel's build scripts, and knows nothing
//! else of it. `host_dir!(path, git_files)` is such a command.
//!
//! xtask hashes the directory as a Merkle tree (`xtask/src/host_tree.rs`):
//! each directory's listing an object named by its hash, hashed again
//! where FSEvents says something changed. It answers the kernel on a
//! virtio console port (`link`): a directory's listing by its hash, a
//! file's bytes by their hash (and where the file is), checked on the host
//! before they're sent. It sends each directory's root when the kernel
//! connects and whenever the tree changed.
//!
//! The variable holds the tree of the last root xtask sent
//! ([`Tree::listed`](purebin_posix::fs::Tree::listed)). A directory is
//! listed on the first look inside, waiting for the answer (one round
//! trip). A file's bytes are asked for when a program opens it, and the
//! program waits for them without holding up the kernel. A new root is
//! taken while the kernel polls and whenever a program exits; it's a new
//! tree, and runs that read what changed run again.
//!
//! Programs see what a tree shows: files and directories 0755 (the host's
//! `x` bits aren't kept), links 0777, owned by root, listings sorted by
//! name, sizes the host's. All times are the kernel's boot time: a
//! program should depend on contents, not on when they were written. Sockets and pipes
//! aren't there.
//!
//! Shortcuts: a file is copied into RAM when opened. A file that changed
//! after its tree was hashed doesn't have its hash: xtask has none to send,
//! the process reading it is aborted (`Process::abort`), and a tool's run
//! retries it, by then with the new root. A change xtask learns of late
//! (FSEvents' latency) can miss a program that exits right after it; its
//! result stands until the new root comes.

#![no_std]

extern crate alloc;

mod dir;
mod link;

pub use dir::{Host, HostDir};
