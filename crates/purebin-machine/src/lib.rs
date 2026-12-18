//! purebin-machine: the machine a purebin kernel runs Linux processes on,
//! and the project's front door, with its goal and principles below.
//!
//! It holds boot and the MMU (page tables, address spaces), traps and the
//! timer, the cores and the threads on them, and the syscall table and its dispatch
//! (stop reports, traces, the exit summary). It holds programs and their
//! processes ([`Program`], [`Process`], their images and the
//! [`Subsystem`] hooks), grouped in [`domain`]s with ids of their own, the ELF and dynamic loaders, the kernel's goals
//! and idle loop, and the devices it needs (console, virtio, clock). A
//! graph is evaluated above it, by `purebin_run::graph`. Harnesses use
//! it directly.
//!
//! The other layers are crates of their own: `purebin-graph` (what a
//! kernel computes), `purebin-posix` (what a Linux program sees: files,
//! descriptors, processes), `purebin-run` (tools, runs and the graph's
//! evaluator), `purebin-net`, `purebin-cache`, `purebin-host`,
//! `purebin-fetch`, `purebin-node`, `purebin-git`, `purebin-map`, and the
//! dashboard's. The repository's `README.md`
//! lists them.
//!
//! **The goal**: run a specific Linux binary on a small kernel of its own,
//! not a Linux clone. purebin is a library of the pieces such a kernel
//! needs. Each program's *harness* (`programs/<name>/src/main.rs`, the
//! kernel's definition) implements only the syscalls that program makes,
//! with whatever shortcuts are safe for it. The user is an AI agent in a
//! tight loop: scaffold a kernel (`cargo xtask new`), run it, and read the
//! report where it stops at the first unimplemented syscall. Then
//! implement or fake that call (a ready-made handler or a few lines), and
//! repeat until the output matches. The repository's `README.md` walks
//! through it.
//!
//! **Code, not configuration.** A kernel is configured by its harness's
//! code and only by it: no config file, no manifest, no xtask options
//! that change what a kernel does (inputs, arguments, environment,
//! memory, handlers). Code already gives all the flexibility needed,
//! which is why purebin is a library. A configuration format would be a
//! second, weaker language next to Rust: it would cover the anticipated
//! cases, then grow options until it is a bad programming language. So:
//! - running a program on other input means another kernel (change or
//!   copy its crate): that's the point of per-program kernels;
//! - when something is awkward to say, improve the library's API (a
//!   helper, a builder method), not xtask;
//! - xtask options choose *how* to run a kernel (`--emulate`,
//!   `--release`, `trace --only=...`), never *what* it does.
//!
//! One exception, named and narrow: [kernel arguments](kernel_args), for
//! inputs that must not change the kernel image. A git revision is one: a
//! new image per commit would miss every cached run. The harness declares
//! each one and decides what its value means.
//!
//! **Computed or observed.** A tool's run is computed: its result, as the
//! harness defines it, is a function of its inputs (its tool, arguments and what it read of its
//! input trees), so the same inputs may be answered with a stored result
//! from the action cache. A test's main output is observed: what the
//! kernel prints and exits with under the test's conditions, and the
//! cache it starts with is one of them. `xtask test` gives each test a
//! cache in which only content-addressed data and the records of labelled
//! tools hold (`Tool::identity`: a build step prepared once on purpose).
//! Its kernel's identity is new at each boot, so the runs a test observes
//! execute every time. A cache kept from an earlier `xtask run` is
//! another condition, and answers them from it. A result that depends on
//! more than its files (the network, a server's state) names that state
//! as an input, so whether it may be reused follows from its inputs too.
//!
//! **Determinism is the harness's.** Programs see the host's real time and
//! real randomness (`getrandom`, `/dev/urandom`, `AT_RANDOM`: [`random`]),
//! as on Linux. purebin doesn't try to make a program reproducible as a
//! whole, only the part of a result that matters for the cache, and that
//! part is the harness's to make deterministic: by projecting it (an
//! output tree without mtimes, a summary without durations), by giving
//! the program what makes it stable (a seed, a fixed date, a handler of
//! its own: `programs/sysinfo`), or by naming what it depends on as an
//! input. A program that must be reproducible as a whole has to
//! cooperate (`SOURCE_DATE_EPOCH`, a seed it takes); the kernel doesn't
//! fake the world for it.
//!
//! A program crate configures a [`Kernel`] in its setup function: the
//! [`Process`] to run, that program's syscall handlers, and its exit code
//! (what `setup` returns). The exit code is a process's status or a
//! graph's code (`purebin_run::wait`), or an `async` block of steps, a
//! future the kernel polls; see [`exit_code`].
//!
//! ```ignore
//! purebin_machine::entry!(setup);
//!
//! fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
//!     let p = k.process(purebin_machine::include_aligned!("../bin/hello"), &["hello"]);
//!     purebin_machine::syscalls!(p, {
//!         WRITE      => purebin_posix::console::write,
//!         EXIT_GROUP => purebin_posix::process::exit,
//!     });
//!     p // the kernel's output: p's exit status
//! }
//! ```
//!
//! Output channels:
//! - The program's fd 1 and [`println!`] go to the PL011 UART (QEMU stdout).
//! - The program's fd 2 and [`klog!`] go to the second UART (QEMU stderr); see [`console`].
//! - [`exit()`] ends QEMU with the given exit code.
//!
//! Where to start: [`Kernel`] (what `setup` configures), [`cores`] (the
//! locks and their order), [`domain`] (a process started by kernel code
//! and its descendants, with ids and a lock of their own: each
//! execution's), `lock`, [`Program`], [`Process`] (`process::load`: the
//! ELF and dynamic loaders), [`Subsystem`], [`syscall`] (dispatch,
//! [`syscalls!`], stop reports), [`args`] ([`handler!`]), [`exit_code`]
//! (its futures), [`goals`] (the idle loop), [`thread`], [`mmu`], [`trap`],
//! [`signal`], [`bytes`], and [`record`](mod@record) ([`record!`], behind every
//! channel's macro). The crate's `user/` is the vDSO
//! ([`Process::no_vdso`]), built into `bin/vdso.so`.

#![no_std]

extern crate alloc;

pub mod arch;
pub use arch::{irq, nr, trap};
pub mod args;
mod boot;
pub mod bytes;
pub mod clock;
pub mod console;
pub mod cores;
pub mod domain;
pub mod exit;
pub mod exit_code;
pub mod goals;
pub mod hash;
pub mod heap;
pub mod kernel;
pub mod kernel_args;
pub mod kstack;
#[doc(hidden)]
pub mod line;
mod lock;
pub mod mmu;
pub mod process;
mod program_trap;
pub mod program;
pub mod random;
pub mod ready;
pub mod record;
pub mod signal;
pub mod simd;
pub mod subsystem;
pub mod syscall;
pub mod thread;
pub mod uart;
pub mod virtio;
mod written;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::panic::PanicInfo;

pub use args::{CHUNK, FdNum, Plain, UserPtr};
pub use bytes::Bytes;
pub use exit::Failure;
pub use exit_code::Status;
pub use cores::KernelLocked;
pub use kernel::Kernel;
pub use process::{Abort, Ended, Process, StateRef};
pub use program::Program;
pub use subsystem::{Subsystem, register_subsystem};
pub use syscall::{Ctx, Errno, Handler, HandlerFn, SysResult};

/// Stops the machine, printing the syscall summary first. xtask exits with
/// `code` ([`console::exit`] hands it over).
///
/// The code is that of what `setup` returned ([`entry!`]), unless the
/// kernel stops for one of its own reasons ([`exit`](mod@exit) lists them).
pub fn exit(code: u32) -> ! {
    use core::sync::atomic::{AtomicUsize, Ordering};
    /// The core that exits, plus one.
    static EXITING: AtomicUsize = AtomicUsize::new(0);
    let me = cores::index() + 1;
    match EXITING.compare_exchange(0, me, Ordering::AcqRel, Ordering::Acquire) {
        // A panic while printing the summary or exporting files: exit now.
        Err(core) if core == me => console::exit(code),
        // Another core exits: it powers off.
        Err(_) => loop {
            arch::wait_for_interrupt();
        },
        Ok(_) => {}
    }
    {
        // No other core runs kernel code while the reports and hooks do.
        domain::stop_others();
        syscall::print_summary();
        for s in subsystem::all_subsystems() {
            s.at_exit();
        }
        // Last: what the hooks sent to the host counts too.
        let ms = clock::uptime_ns() / 1_000_000;
        klog!("ran for {}.{:03} s", ms / 1000, ms % 1000);
    }
    console::exit(code)
}

/// A program's binary for the kernel's architecture: the file at `path`
/// with the architecture's name appended (`../bin/hello.aarch64`,
/// `../bin/hello.x86_64`), where xtask builds a program's `user/` for each
/// (`bin/` isn't in the repository). A kernel built for an architecture
/// its program has no binary for doesn't compile, and xtask says which
/// file is missing before it tries.
///
/// The bytes start on a page boundary (4 KiB): the ELF loader and `mmap`
/// map their pages in place (shared, copy-on-write) instead of copying
/// them into RAM, so a big program isn't in memory twice.
///
/// ```ignore
/// let p = k.process(purebin_machine::include_aligned!("../bin/node"), &["node"]);
/// ```
#[macro_export]
macro_rules! include_aligned {
    ($path:literal) => {{
        #[repr(C, align(4096))]
        struct Aligned<T: ?Sized>(T);
        #[cfg(target_arch = "aarch64")]
        static ALIGNED: &Aligned<[u8]> = &Aligned(*include_bytes!(concat!($path, ".aarch64")));
        #[cfg(target_arch = "x86_64")]
        static ALIGNED: &Aligned<[u8]> = &Aligned(*include_bytes!(concat!($path, ".x86_64")));
        &ALIGNED.0
    }};
}

/// Declares the program kernel's setup function,
/// `fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>>`.
/// It runs after boot, and what it returns is the kernel's exit code
/// ([`exit_code`], [`exit`](mod@exit)): a process (`p`), a graph's code
/// (`purebin_run::wait(run)`), the harness's steps (an `async` block),
/// `core::future::ready(Ok(()))` for a kernel that checks things in setup,
/// `core::future::pending()` for one that only serves.
#[macro_export]
macro_rules! entry {
    ($setup:path) => {
        #[unsafe(no_mangle)]
        fn __purebin_setup(k: &'static mut $crate::Kernel) {
            $crate::exit_code::set($setup(k));
        }
    };
}

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    klog!("KERNEL PANIC: {info}");
    exit(Failure::PANIC.get())
}

/// `v`'s bytes, kept for the rest of the kernel's life.
pub fn leak(v: Vec<u8>) -> &'static [u8] {
    Box::leak(v.into_boxed_slice())
}

/// `b` as a string (invalid UTF-8 replaced), kept for the rest of the
/// kernel's life.
pub fn leak_str(b: &[u8]) -> &'static str {
    Box::leak(String::from_utf8_lossy(b).into_owned().into_boxed_str())
}
