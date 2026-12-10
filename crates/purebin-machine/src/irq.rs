//! Interrupts: the GICv3 of QEMU's `virt` machine (xtask asks for version
//! 3 in both modes), each core's virtual timer, the interrupt one core
//! wakes another with (an SGI, [`wake`]) and the virtio devices'
//! ([`enable_device`]). The timer preempts a program that runs past its
//! time slice ([`crate::thread`]). A device's interrupt only says that the
//! devices are due a poll (`subsystem::poll_if_due`): it wakes the core
//! they go to, or takes it from its program.
//!
//! Interrupts are taken only while a program runs. The kernel runs with
//! them masked: taking an exception masks them, and boot starts masked. So
//! kernel code is never interrupted (cores run it at once, under the locks
//! [`crate::cores`] describes). Programs run with them unmasked (their `PSTATE` has
//! `I` clear). A timer that fires while the kernel runs waits until it
//! returns to the program. A sleeping core is woken by a masked one
//! without taking it ([`drain`]).

use core::arch::asm;
use core::ptr;
use core::sync::atomic::Ordering::Relaxed;

use crate::cores::{self, MAX_CORES};
use crate::trap::TrapFrame;
use crate::{subsystem, thread};

/// QEMU `virt`'s GICv3 distributor.
const GICD: usize = 0x0800_0000;
/// The first redistributor (its `RD_base` frame; `SGI_base` follows).
/// There is one per core, each two 64 KiB frames.
const GICR: usize = 0x080A_0000;
const GICR_STRIDE: usize = 0x2_0000;

/// The SGI one core wakes another with.
const WAKE_INTID: u32 = 0;

/// The EL1 virtual timer's interrupt (PPI 11).
pub const TIMER_INTID: u32 = 27;
/// What `ICC_IAR1_EL1` reads when nothing is pending.
const SPURIOUS: u32 = 1023;
/// The first shared peripheral interrupt: from here on, the devices'.
const FIRST_SPI: u32 = 32;

fn write32(addr: usize, v: u32) {
    // SAFETY: GIC registers in the device region, mapped by `mmu::init`.
    unsafe { ptr::write_volatile(addr as *mut u32, v) }
}

fn read32(addr: usize) -> u32 {
    // SAFETY: as above.
    unsafe { ptr::read_volatile(addr as *const u32) }
}

/// Each core's redistributor (`RD_base`) and affinity (as in
/// `GICR_TYPER`: Aff3.Aff2.Aff1.Aff0), by core index.
static mut REDIST: [(usize, u32); MAX_CORES] = [(0, 0); MAX_CORES];

fn redist(core: usize) -> (usize, u32) {
    // SAFETY: written once at boot (`probe`), before other cores start.
    unsafe { (*ptr::addr_of!(REDIST))[core] }
}

/// Finds the cores: one redistributor each, the boot core's first. At
/// boot, before `mmu::init` (device reads work with the MMU off). Returns
/// how many.
pub fn probe() -> usize {
    let mpidr: u64;
    // SAFETY: reading a system register has no effect.
    unsafe { asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack)) };
    let mine = (mpidr & 0xff_ffff) as u32 | ((mpidr >> 32) as u32 & 0xff) << 24;
    // SAFETY: boot, one core: no other reference to REDIST.
    let table = unsafe { &mut *ptr::addr_of_mut!(REDIST) };
    let mut n = 1;
    let mut frame = GICR;
    loop {
        // SAFETY: GICR_TYPER of a redistributor in the device region.
        let typer = unsafe { ptr::read_volatile((frame + 8) as *const u64) };
        let aff = (typer >> 32) as u32;
        if aff == mine {
            table[0] = (frame, aff);
        } else if n < MAX_CORES {
            table[n] = (frame, aff);
            n += 1;
        }
        if typer & (1 << 4) != 0 {
            break; // Last
        }
        frame += GICR_STRIDE;
    }
    cores::set_count(n);
    n
}

/// Core `core`'s MPIDR value, for PSCI `CPU_ON`.
pub(crate) fn mpidr(core: usize) -> u64 {
    let aff = redist(core).1 as u64;
    (aff & 0xff_ffff) | (aff >> 24) << 32
}

/// Sets up the GIC's distributor, then this core's part ([`init_core`]).
/// Once, at boot, after `mmu::init`.
pub fn init() {
    // Distributor: affinity routing (ARE), then group 1 (single security
    // state: QEMU's `virt` without `secure=on`).
    write32(GICD, 1 << 4);
    while read32(GICD) & (1 << 31) != 0 {} // RWP: the write took effect
    write32(GICD, (1 << 4) | (1 << 1));
    init_core();
}

/// Sets up the calling core's redistributor and CPU interface, with the
/// timer's interrupt and the wake-up SGI enabled, and leaves the timer
/// off.
pub fn init_core() {
    let rd = redist(cores::index()).0;
    let sgi = rd + 0x1_0000;
    // Redistributor: awake.
    let waker = rd + 0x14;
    write32(waker, read32(waker) & !(1 << 1));
    while read32(waker) & (1 << 2) != 0 {}
    // The timer's interrupt and the wake-up: group 1, middle priority,
    // enabled.
    let bits = 1 << TIMER_INTID | 1 << WAKE_INTID;
    write32(sgi + 0x80, read32(sgi + 0x80) | bits);
    for intid in [TIMER_INTID, WAKE_INTID] {
        // SAFETY: a byte of GICR_IPRIORITYR in the mapped device region.
        unsafe { ptr::write_volatile((sgi + 0x400 + intid as usize) as *mut u8, 0x80) };
    }
    write32(sgi + 0x100, bits);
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

/// Enables device interrupt `intid` (an SPI): edge-triggered, so a device
/// whose interrupt stays raised until it's acknowledged
/// (`virtio::ack_interrupts`, before its queues are drained) sends one per
/// change, and to the boot core, as QEMU's GIC may not route one to any
/// core of a set. Under the kernel lock.
pub(crate) fn enable_device(intid: u32) {
    let n = intid as usize;
    let (word, bit) = (4 * (n / 32), 1 << (n % 32));
    write32(GICD + 0x80 + word, read32(GICD + 0x80 + word) | bit); // group 1
    // SAFETY: a byte of GICD_IPRIORITYR, and GICD_IROUTER, in the mapped
    // device region.
    unsafe {
        ptr::write_volatile((GICD + 0x400 + n) as *mut u8, 0x80);
        ptr::write_volatile((GICD + 0x6000 + 8 * n) as *mut u64, mpidr(0));
    }
    let cfg = GICD + 0xc00 + 4 * (n / 16);
    write32(cfg, read32(cfg) | 2 << (2 * (n % 16))); // edge
    write32(GICD + 0x100 + word, bit);
}

/// Fires the timer's interrupt at `ns` since boot (now, if that's past).
pub fn timer_at(ns: u64) {
    cores::mine().timer_kept.store(false, Relaxed);
    let freq: u64;
    // SAFETY: reading the counter frequency.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack)) };
    let ticks = (ns as u128 * freq as u128 / 1_000_000_000) as u64;
    // SAFETY: the EL1 virtual timer is the kernel's.
    unsafe {
        asm!("msr cntv_cval_el0, {}", "msr cntv_ctl_el0, {}", "isb", in(reg) ticks, in(reg) 1u64, options(nomem, nostack))
    };
}

/// The scheduler armed the calling core's timer (`thread::arm_timer`).
pub(crate) fn timer_armed() {
    cores::mine().timer_kept.store(true, Relaxed);
}

/// True if nothing set or stopped the calling core's timer since the
/// scheduler armed it: a trap that changed no thread's deadline or slice
/// (a page fault) needn't arm it again.
pub(crate) fn timer_kept() -> bool {
    cores::mine().timer_kept.load(Relaxed)
}

/// Turns the timer off (its interrupt stops being pending).
pub fn stop_timer() {
    cores::mine().timer_kept.store(false, Relaxed);
    // SAFETY: as above.
    unsafe { asm!("msr cntv_ctl_el0, xzr", "isb", options(nomem, nostack)) };
}

/// Sends core `core` the wake-up SGI. Under QEMU's emulation a core asleep
/// in WFI sometimes stays asleep with the SGI pending, enabled and the
/// highest pending interrupt (seen with QEMU 11.1's emulation, not under
/// HVF), so every such sleep is also bounded by the timer.
pub(crate) fn wake(core: usize) {
    let aff = redist(core).1 as u64;
    let (aff0, aff1, aff2, aff3) = (aff & 0xff, aff >> 8 & 0xff, aff >> 16 & 0xff, aff >> 24);
    let v = 1 << aff0 | aff1 << 16 | (WAKE_INTID as u64) << 24 | aff2 << 32 | aff3 << 48;
    // SAFETY: ICC_SGI1R_EL1: an SGI to one core. The barrier first: the
    // core must see the stores it wakes for (a system register write isn't
    // ordered after them), or it would sleep again.
    unsafe { asm!("dsb ish", "msr S3_0_C12_C11_5, {}", "isb", in(reg) v, options(nostack)) };
}

/// After a sleeping core woke: acknowledges every pending interrupt, with
/// interrupts still masked, so the next sleep isn't cut short. The timer
/// goes off; the kernel arms it again before returning to a program. A
/// device's makes the devices due (the core polls them when it can).
pub(crate) fn drain() {
    loop {
        let intid: u64;
        // SAFETY: reading ICC_IAR1_EL1 acknowledges the highest pending interrupt.
        unsafe { asm!("mrs {}, S3_0_C12_C12_0", out(reg) intid, options(nomem, nostack)) };
        let intid = intid as u32 & 0xff_ffff;
        if intid == SPURIOUS {
            return;
        }
        if intid == TIMER_INTID {
            stop_timer();
        }
        if intid >= FIRST_SPI {
            subsystem::devices_interrupted();
        }
        // SAFETY: ICC_EOIR1_EL1: the end of the interrupt just acknowledged.
        unsafe {
            asm!("msr S3_0_C12_C12_1, {}", "isb", in(reg) intid as u64, options(nomem, nostack))
        };
    }
}

/// An interrupt from a program (the IRQ vector): acknowledges it and, for
/// the timer, lets the scheduler preempt the program `frame` belongs to.
/// A wake-up SGI that came late (the core was no longer asleep) does
/// nothing.
///
/// None pending (spurious) is the timer's too: the trap waited for the
/// kernel lock first, and that wait took the interrupt ([`drain`]). Not
/// preempting then, the program's slice would never be renewed: the timer,
/// armed again for its end, would go off at once, every time.
pub(crate) fn handle(frame: &mut TrapFrame) {
    let intid: u64;
    // SAFETY: reading ICC_IAR1_EL1 acknowledges the highest pending interrupt.
    unsafe { asm!("mrs {}, S3_0_C12_C12_0", out(reg) intid, options(nomem, nostack)) };
    let intid = intid as u32 & 0xff_ffff;
    if intid == SPURIOUS {
        thread::preempt(frame);
        return;
    }
    if intid == TIMER_INTID {
        stop_timer(); // level-triggered: quiet before the end of interrupt
    }
    // SAFETY: ICC_EOIR1_EL1: the end of the interrupt just acknowledged.
    unsafe { asm!("msr S3_0_C12_C12_1, {}", "isb", in(reg) intid as u64, options(nomem, nostack)) };
    // Another core's wake-up while this one runs a program: it may have to
    // leave its thread (a stop, `thread::take_out`). A device's: they're
    // polled now, if the kernel lock is free (else by its holder).
    if intid >= FIRST_SPI {
        subsystem::devices_interrupted();
        subsystem::poll_if_due();
    } else if intid == TIMER_INTID || intid == WAKE_INTID {
        thread::preempt(frame);
    }
}
