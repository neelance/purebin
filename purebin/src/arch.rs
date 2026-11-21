//! Small AArch64 helpers.

use core::arch::asm;

/// Current exception level (0-3).
pub fn current_el() -> u64 {
    let el: u64;
    unsafe { asm!("mrs {}, CurrentEL", out(reg) el, options(nomem, nostack)) };
    (el >> 2) & 0b11
}
