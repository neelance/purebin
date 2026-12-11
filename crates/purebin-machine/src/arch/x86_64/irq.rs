//! The local APIC (each core's timer and wake-ups, xAPIC by MMIO at
//! `0xFEE0_0000`) and the I/O APIC (devices, at `0xFEC0_0000`).
//!
//! Vectors: the timer [`TIMER`], the wake-up [`WAKE`], a TLB shootdown
//! [`SHOOTDOWN`], device input `n` at `DEVICES + n`, the spurious 0xff. A program's interrupt is ended
//! (EOI) at trap entry, as is one taken while the kernel waited
//! (`super::wait_for_interrupt`), which is only noted in the core's
//! [`PerCore`](super::PerCore) for [`drain`].
//!
//! The timer is the local APIC's, one-shot, its rate measured against the
//! TSC at boot ([`init`]).

use core::ptr;
use core::sync::atomic::AtomicU64;
use core::sync::atomic::Ordering::Relaxed;

use super::per_core;
use crate::cores::{self, MAX_CORES};
use crate::trap::TrapFrame;
use crate::{subsystem, thread};

const LAPIC: usize = 0xFEE0_0000;
const IOAPIC: usize = 0xFEC0_0000;

const ID: usize = 0x20;
const EOI: usize = 0xB0;
const SVR: usize = 0xF0;
const ICR_LOW: usize = 0x300;
const ICR_HIGH: usize = 0x310;
const LVT_TIMER: usize = 0x320;
const LVT_LINT0: usize = 0x350;
const LVT_LINT1: usize = 0x360;
const TIMER_INITIAL: usize = 0x380;
const TIMER_CURRENT: usize = 0x390;
const TIMER_DIVIDE: usize = 0x3E0;
const MASKED: u32 = 1 << 16;

/// The timer's vector.
pub const TIMER: u64 = 0x30;
/// Another core's wake-up.
const WAKE: u64 = 0x31;
/// Another core changed page tables: flush the TLB (`super::shootdown`).
pub(crate) const SHOOTDOWN: u64 = 0x32;
/// Device input 0's vector.
const DEVICES: u64 = 0x40;

/// Bits of [`PerCore::pending`](super::PerCore): what came while the
/// core waited.
const PENDING_TIMER: u64 = 1;
const PENDING_DEVICE: u64 = 2;

/// The local APIC timer's rate (Hz), measured at boot.
static TIMER_HZ: AtomicU64 = AtomicU64::new(0);
/// Each core's local APIC ID, for wake-ups.
static APIC_IDS: [AtomicU64; MAX_CORES] = [const { AtomicU64::new(0) }; MAX_CORES];

fn lapic_write(reg: usize, v: u32) {
    // SAFETY: a local APIC register, device memory the kernel maps
    // (`DEVICE_REGION`).
    unsafe { ptr::write_volatile((LAPIC + reg) as *mut u32, v) };
}

fn lapic_read(reg: usize) -> u32 {
    // SAFETY: as above.
    unsafe { ptr::read_volatile((LAPIC + reg) as *const u32) }
}

fn ioapic_write(index: u32, v: u32) {
    // SAFETY: the I/O APIC's index and data registers, device memory the
    // kernel maps; under the kernel lock (or at boot), so no other core
    // writes the index between.
    unsafe {
        ptr::write_volatile(IOAPIC as *mut u32, index);
        ptr::write_volatile((IOAPIC + 0x10) as *mut u32, v);
    }
}

/// How many cores the machine has (QEMU's `-smp`), from fw_cfg: without
/// ACPI there is no table listing them. The boot core starts the others
/// (`boot`).
pub fn probe() -> usize {
    const NB_CPUS: u16 = 0x05;
    let mut n = [0u8; 2];
    super::fw_cfg::select(NB_CPUS);
    super::fw_cfg::read(&mut n);
    let n = (u16::from_le_bytes(n) as usize).clamp(1, MAX_CORES);
    cores::set_count(n);
    n
}

/// Masks every I/O APIC input, sets up the boot core's local APIC, and
/// measures its timer against the TSC. After `mmu::init`.
pub fn init() {
    for n in 0..24 {
        ioapic_write(0x10 + 2 * n, MASKED);
    }
    init_core();
    // One-shot from the top for 10 ms of TSC: the ticks gone are its rate.
    lapic_write(LVT_TIMER, MASKED | TIMER as u32);
    lapic_write(TIMER_INITIAL, u32::MAX);
    let (start, hz) = super::counter();
    while super::counter().0 - start < hz / 100 {}
    let gone = u32::MAX - lapic_read(TIMER_CURRENT);
    lapic_write(TIMER_INITIAL, 0);
    TIMER_HZ.store(gone as u64 * 100, Relaxed);
}

/// Turns on the calling core's local APIC: spurious vector 0xff, timer
/// divided by 1, LINT0 and LINT1 masked.
pub fn init_core() {
    lapic_write(SVR, 0x100 | 0xff);
    lapic_write(TIMER_DIVIDE, 0b1011);
    lapic_write(LVT_LINT0, MASKED);
    lapic_write(LVT_LINT1, MASKED);
    lapic_write(LVT_TIMER, MASKED | TIMER as u32);
    APIC_IDS[cores::index()].store((lapic_read(ID) >> 24) as u64, Relaxed);
    super::take_shootdowns();
}

/// Unmasks I/O APIC input `n`: edge-triggered, to the boot core.
pub(crate) fn enable_device(n: u32) {
    let dest = APIC_IDS[0].load(Relaxed) as u32;
    ioapic_write(0x11 + 2 * n, dest << 24);
    ioapic_write(0x10 + 2 * n, (DEVICES + n as u64) as u32);
}

/// Fires the timer's interrupt at `ns` since boot (now, if that's past).
pub fn timer_at(ns: u64) {
    cores::mine().timer_kept.store(false, Relaxed);
    let delta = ns.saturating_sub(crate::clock::uptime_ns());
    let ticks = (delta as u128 * TIMER_HZ.load(Relaxed) as u128 / 1_000_000_000)
        .clamp(1, u32::MAX as u128) as u32;
    lapic_write(LVT_TIMER, TIMER as u32);
    lapic_write(TIMER_INITIAL, ticks);
}

/// The scheduler armed the calling core's timer (`thread::arm_timer`).
pub(crate) fn timer_armed() {
    cores::mine().timer_kept.store(true, Relaxed);
}

/// True if nothing set or stopped the calling core's timer since the
/// scheduler armed it.
pub(crate) fn timer_kept() -> bool {
    cores::mine().timer_kept.load(Relaxed)
}

/// Turns the timer off.
pub fn stop_timer() {
    cores::mine().timer_kept.store(false, Relaxed);
    lapic_write(LVT_TIMER, MASKED | TIMER as u32);
    lapic_write(TIMER_INITIAL, 0);
}

/// Sends core `core` the wake-up interrupt.
pub(crate) fn wake(core: usize) {
    let id = APIC_IDS[core].load(Relaxed) as u32;
    // The stores it wakes for come first: x86 keeps stores in order, and
    // the ICR write is one.
    lapic_write(ICR_HIGH, id << 24);
    lapic_write(ICR_LOW, WAKE as u32);
}

/// Sends every other core the shootdown interrupt.
pub(crate) fn shootdown_others() {
    const ALL_BUT_SELF: u32 = 0b11 << 18;
    lapic_write(ICR_LOW, ALL_BUT_SELF | SHOOTDOWN as u32);
}

/// Starts the other cores at `vector * 4 KiB` (real mode): INIT, then the
/// start-up interrupt twice, as Intel's MP specification says, to every
/// core but the calling one (the machine's cores are QEMU's `-smp`).
pub(crate) fn start_others(vector: u8) {
    const ALL_BUT_SELF: u32 = 0b11 << 18;
    const ASSERT: u32 = 1 << 14;
    const INIT: u32 = 0b101 << 8;
    const STARTUP: u32 = 0b110 << 8;
    let wait_us = |us: u64| {
        let (start, hz) = super::counter();
        while super::counter().0 - start < hz * us / 1_000_000 {}
    };
    lapic_write(ICR_LOW, ALL_BUT_SELF | ASSERT | INIT);
    wait_us(10_000);
    for _ in 0..2 {
        lapic_write(ICR_LOW, ALL_BUT_SELF | ASSERT | STARTUP | vector as u32);
        wait_us(200);
    }
}

/// Ends the interrupt being taken.
pub(crate) fn eoi() {
    lapic_write(EOI, 0);
}

/// Notes interrupt `v`, taken while the kernel waited, for [`drain`].
pub(crate) fn note(v: u64) {
    let bit = match v {
        TIMER => PENDING_TIMER,
        SHOOTDOWN => {
            super::answer_shootdown();
            0
        }
        DEVICES.. => PENDING_DEVICE,
        _ => 0, // a wake-up: the wait is over, nothing more
    };
    per_core().pending.fetch_or(bit, Relaxed);
}

/// After a sleeping core woke: what came meanwhile. The timer is spent
/// (the kernel arms it again before returning to a program); a device's
/// makes the devices due (the core polls them when it can).
pub(crate) fn drain() {
    let pending = per_core().pending.swap(0, Relaxed);
    if pending & PENDING_TIMER != 0 {
        cores::mine().timer_kept.store(false, Relaxed);
    }
    if pending & PENDING_DEVICE != 0 {
        subsystem::devices_interrupted();
    }
}

/// An interrupt from a program (ended at trap entry): the timer's and a
/// wake-up let the scheduler preempt the program `frame` belongs to; a
/// device's makes the devices due and polls them if the kernel lock is
/// free.
pub(crate) fn handle(frame: &mut TrapFrame) {
    match frame.vector {
        TIMER => {
            cores::mine().timer_kept.store(false, Relaxed);
            thread::preempt(frame);
        }
        WAKE => thread::preempt(frame),
        SHOOTDOWN => super::answer_shootdown(),
        DEVICES.. => {
            subsystem::devices_interrupted();
            subsystem::poll_if_due();
        }
        _ => {}
    }
}
