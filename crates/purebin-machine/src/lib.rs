//! purebin-machine: the machine a purebin kernel runs Linux processes on.
//! Boot and the MMU (page tables, address spaces), traps and the timer,
//! threads on the one CPU, the syscall table and its dispatch (stop
//! reports, traces, the exit summary), programs and their processes
//! ([`Program`], [`Process`], their images and the [`Subsystem`] hooks),
//! the ELF and dynamic loaders, the kernel's goals and idle loop (the
//! graph itself: `purebin_graph`), and the devices it needs (console,
//! virtio, clock). Everything a Linux program sees beyond its process
//! (files, descriptors, sockets, ...) is in the crates above it.
//!
//! Harnesses reach it through the `purebin` crate, which re-exports it
//! and holds the project's goal and principles.

#![no_std]

extern crate alloc;

pub mod args;
pub mod bytes;
pub mod clock;
pub mod arch;
mod boot;
pub mod console;
pub mod exit_code;
pub mod hash;
pub mod heap;
pub mod irq;
pub mod goals;
pub mod kernel;
pub mod kernel_args;
pub mod mmu;
pub mod nr;
pub mod process;
pub mod program;
pub mod ready;
pub mod record;
pub mod simd;
pub mod subsystem;
pub mod syscall;
pub mod thread;
pub mod trap;
pub mod uart;
pub mod virtio;

pub use goals::{Node, Step};
pub use exit_code::{ExitSource, evaluate};
pub use kernel::Kernel;
pub use process::{Ended, Process, StateRef};
pub use program::Program;
pub use subsystem::{Subsystem, register_subsystem};
pub use args::{FdNum, UserPtr};
pub use bytes::Bytes;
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
/// let p = k.process(purebin::include_aligned!("../bin/node"), &["node"]);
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
fn panic(info: &core::panic::PanicInfo) -> ! {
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
    alloc::boxed::Box::leak(alloc::string::String::from_utf8_lossy(b).into_owned().into_boxed_str())
}
