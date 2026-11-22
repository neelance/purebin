//! purebin: building blocks for tiny single-program kernels on QEMU `virt` (AArch64).
//!
//! A program crate configures a [`Kernel`] in its setup function:
//!
//! ```ignore
//! purebin::entry!(setup);
//!
//! fn setup(k: &mut Kernel) {
//!     k.program(include_bytes!("../bin/hello"), &["hello"]);
//!     k.syscall(nr::WRITE, sys::io::write);
//!     k.syscall(nr::EXIT_GROUP, sys::process::exit);
//! }
//! ```
//!
//! Output channels:
//! - The program's fd 1 and [`println!`] go to the PL011 UART (QEMU stdout).
//! - The program's fd 2 and [`klog!`] go to the second UART (QEMU stderr); see [`console`].
//! - [`exit`] ends QEMU with the given exit code.

#![no_std]

extern crate alloc;

pub mod args;
pub mod arch;
mod boot;
pub mod console;
pub mod fs;
pub mod heap;
mod kernel;
pub mod mmu;
pub mod nr;
pub mod process;
pub mod sys;
pub mod syscall;
pub mod thread;
pub mod trap;
pub mod uart;

pub use kernel::Kernel;
pub use args::{FdNum, UserPtr};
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
        let k = kernel::get();
        for path in k.exports.iter().flatten() {
            let data = k.fs.lookup(path.as_bytes()).ok().map(|i| k.fs.file(i).data());
            console::export_file(path, data);
        }
    }
    console::exit(code)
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
