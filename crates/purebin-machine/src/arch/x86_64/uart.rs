//! The 16550 UARTs of QEMU's `microvm` machine, by port, for
//! [`crate::uart`]. xtask adds the second:
//!
//! - stdout at port 0x3f8;
//! - the kernel's at port 0x2f8.

use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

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

/// The transmit FIFO's depth, once it's on ([`write()`]).
const FIFO: usize = 16;

/// Whether each UART's FIFO is on: [`STDOUT`]'s, [`KERNEL`]'s.
static FIFO_ON: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

/// Sends `bytes`: up to the FIFO's depth each time the transmitter is
/// empty, so the line status is read once per 16 bytes, not per byte. In
/// a virtual machine each read is an exit to the hypervisor (in a nested
/// one, about 7 µs). The first write turns the FIFO on.
pub(crate) fn write(port: Port, bytes: &[u8]) {
    let on = &FIFO_ON[usize::from(port == KERNEL)];
    if !on.load(Relaxed) {
        // FIFO control: on, both FIFOs cleared.
        outb(port + 2, 0b111);
        on.store(true, Relaxed);
    }
    for chunk in bytes.chunks(FIFO) {
        // With the FIFO on, THRE means it's empty.
        while inb(port + 5) & LSR_THRE == 0 {}
        for &c in chunk {
            outb(port, c);
        }
    }
}

/// Waits until everything written has left the UART.
pub(crate) fn drain(port: Port) {
    while inb(port + 5) & LSR_TEMT == 0 {}
}
