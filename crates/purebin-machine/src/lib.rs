//! purebin-machine: the machine a purebin kernel runs Linux processes on,
//! and the project's front door: its goal and principles, below.
//! Boot and the MMU (page tables, address spaces), traps and the timer,
//! threads on the one CPU, the syscall table and its dispatch (stop
//! reports, traces, the exit summary), programs and their processes
//! ([`Program`], [`Process`], their images and the [`Subsystem`] hooks),
//! the ELF and dynamic loaders, the kernel's jobs and idle loop
//! (a graph is evaluated above it: `purebin_run::graph`), and the
//! devices it needs (console, virtio, clock). Harnesses use it directly.
//!
//! The other layers are crates of their own: `purebin-graph` (what a
//! kernel computes), `purebin-posix` (what a Linux program sees: files,
//! descriptors, processes, runs; and the graph's evaluator,
//! `purebin_run::graph`), `purebin-net`, `purebin-cache`,
//! `purebin-host`, `purebin-fetch`, `purebin-node`, `purebin-git`, `purebin-map`,
//! `purebin-timeline`, and the dashboard's (the repository's `README.md`
//! lists them).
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
//! starts with is one of them. `xtask test` gives each test a cache in
//! which only content-addressed data and the records of labelled tools
//! hold for it (`Tool::identity`: a build step prepared once on purpose;
//! its kernel's identity is new at each boot), so the runs
//! a test observes execute in it every time; a cache kept from an earlier
//! `xtask run` is another condition, and answers them from it. A result
//! that depends on more than its files (the network, a server's state)
//! names that state as an input, so whether it may be reused follows
//! from its inputs too.
//!
//! A program crate configures a [`Kernel`] in its setup function: the
//! [`Process`] to run, that program's syscall handlers, and what to
//! compute: its exit code ([`Kernel::exit_code`]: a process's status, or
//! a graph's code, `purebin_run::evaluate`; see [`exit_code`]).
//!
//! ```ignore
//! purebin_machine::entry!(setup);
//!
//! fn setup(k: &mut Kernel) {
//!     let p = k.process(include_bytes!("../bin/hello"), &["hello"]);
//!     purebin_machine::syscalls!(p, {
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

extern crate alloc;

pub mod arch;
pub mod args;
mod boot;
pub mod bytes;
pub mod clock;
pub mod console;
pub mod exit_code;
pub mod goals;
pub mod hash;
pub mod heap;
pub mod irq;
pub mod kernel;
pub mod kernel_args;
pub mod mmu;
pub mod nr;
pub mod process;
pub mod program;
pub mod ready;
pub mod record;
pub mod signal;
pub mod simd;
pub mod subsystem;
pub mod syscall;
pub mod thread;
pub mod trap;
pub mod uart;
pub mod virtio;

pub use args::{FdNum, UserPtr};
pub use bytes::Bytes;
pub use exit_code::Job;
pub use kernel::Kernel;
pub use process::{Ended, Process, StateRef};
pub use program::Program;
pub use subsystem::{Subsystem, register_subsystem};
pub use syscall::{Ctx, Errno, Handler, HandlerFn, SysResult};

/// Exit code used when the kernel itself panics or faults.
pub const KERNEL_PANIC_EXIT_CODE: u32 = 101;

/// Stops the machine; QEMU exits with `code`. Prints the syscall summary first.
pub fn exit(code: u32) -> ! {
    use core::sync::atomic::{AtomicBool, Ordering};
    static EXITING: AtomicBool = AtomicBool::new(false);
    // Guard against a panic while printing the summary or exporting files.
    if !EXITING.load(Ordering::Relaxed) {
        EXITING.store(true, Ordering::Relaxed);
        syscall::print_summary();
        for s in subsystem::all_subsystems() {
            s.at_exit();
        }
    }
    console::exit(code)
}

/// Like `include_bytes!`, but the bytes start on a page boundary (4 KiB).
/// Use it for binaries and shared libraries: the ELF loader and `mmap` then
/// map their pages in place (shared, copy-on-write) instead of copying
/// them into RAM, so a big program isn't in memory twice.
///
/// ```ignore
/// let p = k.process(purebin_machine::include_aligned!("../bin/node"), &["node"]);
/// ```
#[macro_export]
macro_rules! include_aligned {
    ($path:expr) => {{
        #[repr(C, align(4096))]
        struct Aligned<T: ?Sized>(T);
        static ALIGNED: &Aligned<[u8]> = &Aligned(*include_bytes!($path));
        &ALIGNED.0
    }};
}

/// Declares the program kernel's setup function, `fn setup(k: &mut Kernel)`.
/// It runs after boot; then the configured program starts. Without a
/// program, the kernel exits with code 0 after setup returns.
#[macro_export]
macro_rules! entry {
    ($setup:path) => {
        #[unsafe(no_mangle)]
        fn __purebin_setup(k: &mut $crate::Kernel) {
            let setup: fn(&mut $crate::Kernel) = $setup;
            setup(k)
        }
    };
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    klog!("KERNEL PANIC: {info}");
    exit(KERNEL_PANIC_EXIT_CODE)
}

/// `v`'s bytes, kept for the rest of the kernel's life.
pub fn leak(v: alloc::vec::Vec<u8>) -> &'static [u8] {
    alloc::boxed::Box::leak(v.into_boxed_slice())
}

/// `b` as a string (invalid UTF-8 replaced), kept for the rest of the
/// kernel's life.
pub fn leak_str(b: &[u8]) -> &'static str {
    alloc::boxed::Box::leak(
        alloc::string::String::from_utf8_lossy(b)
            .into_owned()
            .into_boxed_str(),
    )
}
