//! PL011 UARTs of QEMU's `virt` machine. QEMU provides the second one when
//! started with two `-serial` options (xtask always does):
//!
//! - [`STDOUT`] at `0x0900_0000`: the program's stdout (QEMU's stdout).
//! - [`KERNEL`] at `0x0904_0000`: kernel log and program stderr (QEMU's stderr).

use core::fmt::{self, Write};
use core::ptr::{read_volatile, write_volatile};

use crate::lock::Lock;

const FR_OFFSET: usize = 0x18; // flag register
const FR_BUSY: u32 = 1 << 3; // still transmitting
const FR_TXFF: u32 = 1 << 5; // transmit FIFO full

/// Held while bytes go out, so a core's write isn't interleaved with
/// another's. Taken by nothing else while held (a leaf).
static OUT: Lock = Lock::new();

#[derive(Clone, Copy)]
pub struct Uart {
    base: usize,
}

/// The program's stdout.
pub const STDOUT: Uart = Uart { base: 0x0900_0000 };
/// Kernel log and the program's stderr.
pub const KERNEL: Uart = Uart { base: 0x0904_0000 };

impl Uart {
    pub fn putc(self, c: u8) {
        // SAFETY: the PL011's data and flag registers, device memory mapped
        // by `mmu::init`.
        unsafe {
            while read_volatile((self.base + FR_OFFSET) as *const u32) & FR_TXFF != 0 {}
            write_volatile(self.base as *mut u32, c as u32);
        }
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
        // SAFETY: the PL011's flag register, device memory mapped by
        // `mmu::init`.
        unsafe { while read_volatile((self.base + FR_OFFSET) as *const u32) & FR_BUSY != 0 {} }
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
