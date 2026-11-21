//! purebin: building blocks for tiny single-program kernels on QEMU `virt` (AArch64).
//!
//! Output channels:
//! - [`print!`]/[`println!`] write to the PL011 UART: the *program's* output (QEMU stdout).
//! - [`klog!`] writes to stderr via semihosting: *kernel* diagnostics.
//! - [`exit`] ends QEMU with the given exit code.

#![no_std]

pub mod arch;
mod boot;
pub mod semihosting;
pub mod uart;

/// Exit code used when the kernel itself panics.
pub const KERNEL_PANIC_EXIT_CODE: u32 = 101;

/// Stops the machine; QEMU exits with `code`.
pub fn exit(code: u32) -> ! {
    semihosting::exit(code)
}

/// Declares the program kernel's entry function, called after boot:
/// `purebin::entry!(main);` with `fn main()`. Returning exits with code 0.
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[unsafe(no_mangle)]
        extern "C" fn __purebin_main() {
            let main: fn() = $main;
            main()
        }
    };
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    klog!("KERNEL PANIC: {info}");
    exit(KERNEL_PANIC_EXIT_CODE)
}
