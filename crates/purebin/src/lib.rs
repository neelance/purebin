//! purebin: building blocks for tiny single-program kernels on QEMU `virt` (AArch64).
//!
//! This crate is the project's front door: its goal and principles, and
//! the machine a kernel runs processes on (`purebin-machine`, re-exported
//! here: `purebin::Kernel`, `purebin::syscalls!`, ...). The other layers
//! are crates of their own: `purebin-graph` (what a kernel computes),
//! `purebin-posix` (what a Linux program sees: files, descriptors,
//! processes, runs; and the graph's evaluator, `purebin_posix::graph`), `purebin-net`, `purebin-host`, `purebin-fetch`,
//! `purebin-node`, `purebin-git`, `purebin-map`, `purebin-timeline`, and
//! the dashboard's (the repository's `README.md` lists them).
//!
//! **The goal**: run a specific Linux binary on a small kernel of its own,
//! not a Linux clone. purebin is a library of the pieces such a kernel
//! needs; each program's *harness* (`programs/<name>/src/main.rs`, the
//! kernel's definition) implements only the syscalls that program
//! makes, with whatever shortcuts are safe for it. The user is an AI
//! agent, in a tight loop: scaffold a kernel (`cargo xtask new`), run
//! it, read the report where it stops at the first unimplemented
//! syscall, implement or fake that call (a ready-made handler or a few
//! lines), repeat until the output matches (the repository's
//! `README.md`).
//!
//! **Code, not configuration.** A kernel is configured by its harness's
//! code and only by it: no config file, no manifest, no xtask options
//! that change what a kernel does (inputs, arguments, environment,
//! memory, handlers). Code already gives all the flexibility needed,
//! which is why purebin is a library; a configuration format would be a
//! second, weaker language next to Rust, covering the anticipated cases
//! and then growing options until it is a bad programming language. So:
//! - running a program on other input means another kernel (change or
//!   copy its crate): that's the point of per-program kernels;
//! - when something is awkward to say, improve the library's API (a
//!   helper, a builder method), not xtask;
//! - xtask options choose *how* to run a kernel (`--emulate`,
//!   `--release`, `trace --only=...`), never *what* it does.
//!
//! One exception, named and narrow: [kernel arguments](kernel_args), for
//! inputs that must not change the kernel image (a git revision: a new
//! image per commit would miss every cached run). The harness declares
//! each one and decides what its value means.
//!
//! **Computed or observed.** A tool's run is computed: its result is a
//! function of its inputs (its tool, arguments and what it read of its
//! input trees), so the same inputs may be answered with a stored result
//! (the action cache). A test's main output is observed: what the kernel
//! prints and exits with under the test's conditions, and the cache it
//! starts with is one of them. `xtask test` gives each test a fresh cache
//! holding only content-addressed data and the records of labelled tools
//! (`Tool::identity`: a build step prepared once on purpose), so the runs
//! a test observes execute in it every time; a cache kept from an earlier
//! `xtask run` is another condition, and answers them from it. A result
//! that depends on more than its files (the network, a server's state)
//! names that state as an input, so whether it may be reused follows
//! from its inputs too.
//!
//! A program crate configures a [`Kernel`] in its setup function: the
//! [`Process`] to run, that program's syscall handlers, and what to
//! compute: its exit code ([`Kernel::exit_code`]: a process's status, or
//! a graph's code, `purebin_posix::evaluate`; see [`exit_code`]).
//!
//! ```ignore
//! purebin::entry!(setup);
//!
//! fn setup(k: &mut Kernel) {
//!     let p = k.process(include_bytes!("../bin/hello"), &["hello"]);
//!     purebin::syscalls!(p, {
//!         WRITE      => purebin_posix::console::write,
//!         EXIT_GROUP => purebin_posix::process::exit,
//!     });
//!     k.exit_code(p); // the kernel's output: p's exit status
//! }
//! ```
//!
//! Output channels:
//! - The program's fd 1 and [`println!`] go to the PL011 UART (QEMU stdout).
//! - The program's fd 2 and [`klog!`] go to the second UART (QEMU stderr); see [`console`].
//! - [`exit`] ends QEMU with the given exit code.

#![no_std]

pub use purebin_machine::*;
