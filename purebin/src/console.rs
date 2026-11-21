//! The kernel's channel to the host: log lines, the program's stderr, and the
//! exit code. Everything goes to the second UART ([`uart::KERNEL`]), which
//! QEMU writes to its stderr. This works the same with CPU emulation and with
//! hardware acceleration (where Arm semihosting is not available).
//!
//! To exit, the kernel writes [`EXIT_MARKER`] followed by the code and a
//! newline, then powers off with PSCI `SYSTEM_OFF`. xtask turns the marker
//! into its own exit code and doesn't show the line.

use core::arch::asm;
use core::fmt::{self, Write};

use crate::uart::KERNEL;

/// Starts the exit line: `ESC "purebin-exit=" code "\n"`. The escape byte
/// keeps program stderr output from forging it by accident.
pub const EXIT_MARKER: &str = "\x1bpurebin-exit=";

/// Starts a file sent to the host: `ESC "purebin-file=" len " " path "\n"`,
/// followed by exactly `len` raw bytes. `len` is `-1` if the file doesn't exist.
pub const FILE_MARKER: &str = "\x1bpurebin-file=";

/// Sends a file's contents to the host (see [`FILE_MARKER`]).
pub fn export_file(path: &str, data: Option<&[u8]>) {
    match data {
        Some(d) => {
            let _ = write!(Stderr, "{FILE_MARKER}{} {path}\n", d.len());
            write_stderr(d);
        }
        None => {
            let _ = write!(Stderr, "{FILE_MARKER}-1 {path}\n");
        }
    }
}

/// Writes raw bytes to the host's stderr.
pub fn write_stderr(bytes: &[u8]) {
    KERNEL.write_bytes(bytes);
}

/// Ends emulation: reports `code` to xtask, then powers off.
pub fn exit(code: u32) -> ! {
    let _ = write!(Stderr, "{EXIT_MARKER}{code}\n");
    KERNEL.flush();
    // PSCI SYSTEM_OFF; QEMU virt's PSCI conduit is HVC (no EL2/EL3 firmware).
    unsafe { asm!("hvc #0", in("x0") 0x8400_0008u64, options(nomem, nostack)) };
    loop {
        unsafe { asm!("wfe", options(nomem, nostack)) };
    }
}

pub struct Stderr;

impl Write for Stderr {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        write_stderr(s.as_bytes());
        Ok(())
    }
}

#[doc(hidden)]
pub fn _log(args: fmt::Arguments) {
    let _ = writeln!(Stderr, "[kernel] {args}");
}

/// Kernel diagnostic line on the host's stderr, prefixed with `[kernel]`.
#[macro_export]
macro_rules! klog {
    ($($arg:tt)*) => { $crate::console::_log(format_args!($($arg)*)) };
}
