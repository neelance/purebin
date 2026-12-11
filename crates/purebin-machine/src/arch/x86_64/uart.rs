//! The 16550 UARTs of QEMU's `microvm` machine, by port. xtask adds the
//! second (at 0x2f8):
//!
//! - [`STDOUT`] at port 0x3f8: the program's stdout (QEMU's stdout).
//! - [`KERNEL`] at port 0x2f8: kernel log and program stderr (QEMU's stderr).

use core::fmt::{self, Write};

use super::{inb, outb};
use crate::lock::Lock;

/// Line status: the transmit holding register is empty.
const LSR_THRE: u8 = 1 << 5;
/// Line status: everything sent.
const LSR_TEMT: u8 = 1 << 6;

/// Held while bytes go out, so a core's write isn't interleaved with
/// another's. Taken by nothing else while held (a leaf).
static OUT: Lock = Lock::new();

#[derive(Clone, Copy)]
pub struct Uart {
    port: u16,
}

/// The program's stdout.
pub const STDOUT: Uart = Uart { port: 0x3f8 };
/// Kernel log and the program's stderr.
pub const KERNEL: Uart = Uart { port: 0x2f8 };

impl Uart {
    pub fn putc(self, c: u8) {
        while inb(self.port + 5) & LSR_THRE == 0 {}
        outb(self.port, c);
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
        while inb(self.port + 5) & LSR_TEMT == 0 {}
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
