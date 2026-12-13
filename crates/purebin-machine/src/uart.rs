//! The console: two UARTs, which xtask always gives QEMU.
//!
//! - [`STDOUT`]: the program's stdout (QEMU's stdout).
//! - [`KERNEL`]: kernel log and program stderr (QEMU's stderr).
//!
//! Where they are and how a byte is sent are the architecture's
//! (`arch::uart`).

use core::fmt::{self, Write};

use crate::arch::uart::{self as port, Port};
use crate::lock::Lock;

/// Held while bytes go out, so a core's write isn't interleaved with
/// another's. Taken by nothing else while held (a leaf).
static OUT: Lock = Lock::new();

/// One of the two UARTs.
#[derive(Clone, Copy)]
pub struct Uart(Port);

/// The program's stdout.
pub const STDOUT: Uart = Uart(port::STDOUT);
/// Kernel log and the program's stderr.
pub const KERNEL: Uart = Uart(port::KERNEL);

impl Uart {
    pub fn putc(self, c: u8) {
        port::putc(self.0, c);
    }

    /// Writes raw bytes (no newline translation), not interleaved with
    /// another core's.
    pub fn write_bytes(self, bytes: &[u8]) {
        let _out = OUT.guard();
        for &b in bytes {
            self.putc(b);
        }
    }

    /// Waits until everything written has left the UART.
    pub fn flush(self) {
        port::drain(self.0);
    }
}

/// `print!` target: stdout, with `\n` → `\r\n` for terminals.
struct Console;

impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let _out = OUT.guard();
        for b in s.bytes() {
            if b == b'\n' {
                STDOUT.putc(b'\r');
            }
            STDOUT.putc(b);
        }
        Ok(())
    }
}

pub fn _print(args: fmt::Arguments<'_>) {
    let _ = Console.write_fmt(args);
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => { $crate::uart::_print(format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($arg:tt)*) => { $crate::print!("{}\n", format_args!($($arg)*)) };
}

/// Writes raw bytes to stdout (no newline translation): the program's own output.
pub fn write_bytes(bytes: &[u8]) {
    STDOUT.write_bytes(bytes);
}
