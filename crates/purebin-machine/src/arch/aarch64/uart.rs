//! The PL011 UARTs of QEMU's `virt` machine, for [`crate::uart`]. QEMU
//! provides the second one when started with two `-serial` options:
//!
//! - stdout at `0x0900_0000`;
//! - the kernel's at `0x0904_0000`.

use core::ptr::{read_volatile, write_volatile};

const FR_OFFSET: usize = 0x18; // flag register
const FR_BUSY: u32 = 1 << 3; // still transmitting
const FR_TXFF: u32 = 1 << 5; // transmit FIFO full

/// A UART's base address.
pub(crate) type Port = usize;

pub(crate) const STDOUT: Port = 0x0900_0000;
pub(crate) const KERNEL: Port = 0x0904_0000;

/// Sends `c` once the transmit FIFO has room.
pub(crate) fn putc(base: Port, c: u8) {
    // SAFETY: the PL011's data and flag registers, device memory mapped
    // by `mmu::init`.
    unsafe {
        while read_volatile((base + FR_OFFSET) as *const u32) & FR_TXFF != 0 {}
        write_volatile(base as *mut u32, c as u32);
    }
}

/// Sends `bytes`, each once the FIFO has room.
pub(crate) fn write(base: Port, bytes: &[u8]) {
    for &c in bytes {
        putc(base, c);
    }
}

/// Waits until everything written has left the UART.
pub(crate) fn drain(base: Port) {
    // SAFETY: the PL011's flag register, device memory mapped by
    // `mmu::init`.
    unsafe { while read_volatile((base + FR_OFFSET) as *const u32) & FR_BUSY != 0 {} }
}
