//! Interrupts: the GICv3 of QEMU's `virt` machine (xtask asks for version
//! 3 in both modes) and the virtual timer's interrupt, which preempts a
//! program that runs past its time slice ([`crate::thread`]).
//!
//! Interrupts are taken only while a program runs: the kernel runs with
//! them masked (taking an exception masks them, and boot starts masked),
//! so kernel code is never interrupted and its state needs no locking.
//! Programs run with them unmasked (their `PSTATE` has `I` clear). A timer
//! that fires while the kernel runs waits until it returns to the program.
//!
//! The timer is armed whenever a program runs, for the end of its time
//! slice or a sleeping thread's deadline ([`thread::arm_timer`](crate::thread)).

use core::arch::asm;
use core::ptr;

use crate::thread;
use crate::trap::TrapFrame;

/// QEMU `virt`'s GICv3 distributor.
const GICD: usize = 0x0800_0000;
/// The redistributor of CPU 0 (its `RD_base` frame; `SGI_base` follows).
const GICR: usize = 0x080A_0000;
const GICR_SGI: usize = GICR + 0x1_0000;

/// The EL1 virtual timer's interrupt (PPI 11).
pub const TIMER_INTID: u32 = 27;
/// What `ICC_IAR1_EL1` reads when nothing is pending.
const SPURIOUS: u32 = 1023;

fn write32(addr: usize, v: u32) {
    // SAFETY: GIC registers in the device region, mapped by `mmu::init`.
    unsafe { ptr::write_volatile(addr as *mut u32, v) }
}

fn read32(addr: usize) -> u32 {
    // SAFETY: as above.
    unsafe { ptr::read_volatile(addr as *const u32) }
}

/// Sets up the GIC (distributor, CPU 0's redistributor, the CPU interface)
/// with the timer's interrupt enabled, and leaves the timer off. Once, at
/// boot, after `mmu::init`.
pub fn init() {
    // Distributor: affinity routing (ARE), then group 1 (single security
    // state: QEMU's `virt` without `secure=on`).
    write32(GICD, 1 << 4);
    while read32(GICD) & (1 << 31) != 0 {} // RWP: the write took effect
    write32(GICD, (1 << 4) | (1 << 1));
    // Redistributor: awake.
    let waker = GICR + 0x14;
    write32(waker, read32(waker) & !(1 << 1));
    while read32(waker) & (1 << 2) != 0 {}
    // The timer's interrupt: group 1, middle priority, enabled.
    write32(GICR_SGI + 0x80, read32(GICR_SGI + 0x80) | 1 << TIMER_INTID);
    // SAFETY: a byte of GICR_IPRIORITYR in the mapped device region.
    unsafe { ptr::write_volatile((GICR_SGI + 0x400 + TIMER_INTID as usize) as *mut u8, 0x80) };
    write32(GICR_SGI + 0x100, 1 << TIMER_INTID);
    stop_timer();
    // CPU interface: system registers, every priority, group 1 on.
    // SAFETY: EL1 configuring its own GIC CPU interface.
    unsafe {
        asm!(
            "mrs {t}, S3_0_C12_C12_5", // ICC_SRE_EL1
            "orr {t}, {t}, #1",        // SRE
            "msr S3_0_C12_C12_5, {t}",
            "isb",
            "msr S3_0_C4_C6_0, {ff}",  // ICC_PMR_EL1
            "msr S3_0_C12_C12_3, xzr", // ICC_BPR1_EL1
            "msr S3_0_C12_C12_7, {one}", // ICC_IGRPEN1_EL1
            "isb",
            t = out(reg) _,
            ff = in(reg) 0xffu64,
            one = in(reg) 1u64,
            options(nostack),
        );
    }
}

/// Fires the timer's interrupt at `ns` since boot (now, if that's past).
pub fn timer_at(ns: u64) {
    let freq: u64;
    // SAFETY: reading the counter frequency.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack)) };
    let ticks = (ns as u128 * freq as u128 / 1_000_000_000) as u64;
    // SAFETY: the EL1 virtual timer is the kernel's.
    unsafe {
        asm!("msr cntv_cval_el0, {}", "msr cntv_ctl_el0, {}", "isb", in(reg) ticks, in(reg) 1u64, options(nomem, nostack))
    };
}

/// Turns the timer off (its interrupt stops being pending).
pub fn stop_timer() {
    // SAFETY: as above.
    unsafe { asm!("msr cntv_ctl_el0, xzr", "isb", options(nomem, nostack)) };
}

/// An interrupt from a program (the IRQ vector): acknowledges it and, for
/// the timer, lets the scheduler preempt (`frame` is the program's).
pub(crate) fn handle(frame: &mut TrapFrame) {
    let intid: u64;
    // SAFETY: reading ICC_IAR1_EL1 acknowledges the highest pending interrupt.
    unsafe { asm!("mrs {}, S3_0_C12_C12_0", out(reg) intid, options(nomem, nostack)) };
    let intid = intid as u32 & 0xff_ffff;
    if intid == SPURIOUS {
        return;
    }
    if intid == TIMER_INTID {
        stop_timer(); // level-triggered: quiet before the end of interrupt
    }
    // SAFETY: ICC_EOIR1_EL1: the end of the interrupt just acknowledged.
    unsafe { asm!("msr S3_0_C12_C12_1, {}", "isb", in(reg) intid as u64, options(nomem, nostack)) };
    if intid == TIMER_INTID {
        thread::preempt(frame);
    }
}
