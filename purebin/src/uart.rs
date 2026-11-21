//! PL011 UART driver for QEMU's `virt` machine (MMIO at 0x0900_0000).

use core::fmt::{self, Write};
use core::ptr::{read_volatile, write_volatile};

const BASE: usize = 0x0900_0000;
const DR: *mut u32 = BASE as *mut u32; // data register
const FR: *const u32 = (BASE + 0x18) as *const u32; // flag register
const FR_TXFF: u32 = 1 << 5; // transmit FIFO full

pub struct Uart;

impl Uart {
    pub fn putc(&mut self, c: u8) {
        unsafe {
            while read_volatile(FR) & FR_TXFF != 0 {}
            write_volatile(DR, c as u32);
        }
    }
}

impl Write for Uart {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                self.putc(b'\r');
            }
            self.putc(b);
        }
        Ok(())
    }
}

pub fn _print(args: fmt::Arguments) {
    let _ = Uart.write_fmt(args);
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

/// Writes raw bytes (no newline translation): the program's own output.
pub fn write_bytes(bytes: &[u8]) {
    for &b in bytes {
        Uart.putc(b);
    }
}
