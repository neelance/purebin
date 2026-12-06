//! The host's directories as inputs: [`Host`], a variable holding the
//! trees of a directory on the Mac that [`host_dir!`] declares. xtask
//! hashes the directory; the kernel reads it over 9P2000.L (`p9`).
//!
//! ```ignore
//! let app = purebin_host::Host::new(purebin_host::host_dir!("../../../example/app"));
//! files.mount("/app", app);                // or a tool's run's input
//! ```
//!
//! [`host_dir!`](crate::host_dir) declares the directory in the harness:
//! its path, relative to the current file, goes into the kernel image's
//! `.purebin_host_dirs` section, where xtask reads it to share the
//! directory with QEMU. Nothing else decides what a kernel sees of the
//! host.
//!
//! With a list command (`host_dir!(path, list = [..], ..)`) the directory
//! has only the files the command prints. xtask runs it on the host, in
//! the directory, as it runs a kernel's build scripts, and knows nothing
//! else of it. `host_dir!(path, git_files)` is such a command.
//!
//! xtask hashes the directory as a Merkle tree (`xtask/src/host_tree.rs`):
//! each directory's listing an object named by its hash, the root's hash
//! in a file, written again when FSEvents says something changed. All
//! three are shared read-only over 9P2000.L (QEMU's `virtio-9p-device`;
//! the transport is `virtio-drivers`' `VirtIO9p`, the client `p9`): the
//! directory itself under the record's tag, the listings as `pbtrees`, the
//! roots as `pbroots` (a file per directory, named by its tag).
//!
//! The variable holds the tree of the root it last read
//! ([`Tree::listed`](purebin_posix::fs::Tree::listed)). A directory is
//! listed on the first look inside; a file is read when a program opens
//! it, and checked against its hash.
//! The root is read again at most every `CHECK_MS` while the kernel
//! polls, and whenever a program exits. A new root is a new tree, and runs
//! that read what changed run again.
//!
//! Programs see what a tree shows: files and directories 0755 (the host's
//! `x` bits aren't kept), links 0777, owned by root, listings sorted by
//! name, sizes the host's. All times are 2026-01-01: a program should
//! depend on contents, not on when they were written. Sockets and pipes
//! aren't there.
//!
//! Shortcuts: requests are synchronous (the CPU waits for the host, no
//! other thread runs). A file is copied into RAM when opened. A file that
//! changed after its root was written doesn't match its hash: the process
//! reading it is aborted (`Process::abort`), and a tool's run retries it,
//! by then with the new root. A change xtask learns of late (FSEvents'
//! latency) can miss a program that exits right after it; its result
//! stands until the new root is read.

#![no_std]

extern crate alloc;

mod dir;
mod p9;

pub use dir::{Host, HostDir};
