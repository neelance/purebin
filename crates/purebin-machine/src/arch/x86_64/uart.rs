//! The 16550 UARTs of QEMU's `microvm` machine, by port, for
//! [`crate::uart`]. xtask adds the second:
//!
//! - stdout at port 0x3f8;
//! - the kernel's at port 0x2f8.

use super::{inb, outb};

/// Line status: the transmit holding register is empty.
const LSR_THRE: u8 = 1 << 5;
/// Line status: everything sent.
const LSR_TEMT: u8 = 1 << 6;

/// A UART's first I/O port.
pub(crate) type Port = u16;

pub(crate) const STDOUT: Port = 0x3f8;
pub(crate) const KERNEL: Port = 0x2f8;

/// Sends `c` once the transmit holding register is empty.
pub(crate) fn putc(port: Port, c: u8) {
    while inb(port + 5) & LSR_THRE == 0 {}
    outb(port, c);
}

/// Waits until everything written has left the UART.
pub(crate) fn drain(port: Port) {
    while inb(port + 5) & LSR_TEMT == 0 {}
}
