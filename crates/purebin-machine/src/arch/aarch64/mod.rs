//! AArch64 on QEMU's `virt` machine: what [`crate::arch`] names.

use core::arch::asm;

use crate::thread::ThreadPointer;

/// Reads ID register `$name` (assembler name or `S3_0_C0_Cn_m`).
macro_rules! id_reg {
    ($name:literal) => {{
        let v: u64;
        // SAFETY: ID registers are readable at EL1; reserved ones read as 0.
        unsafe { core::arch::asm!(concat!("mrs {}, ", $name), out(reg) v, options(nomem, nostack)) };
        v
    }};
}

pub(crate) mod boot;
pub mod irq;
pub mod nr;
pub mod pte;
pub(crate) mod sha256;
pub mod signal;
pub mod simd;
pub mod trap;
pub mod uart;

/// QEMU `virt`'s RAM: where it starts. `mmu::RAM_SIZE` of it is the
/// kernel's.
pub const RAM_START: usize = 0x4000_0000;
/// Device MMIO (GIC, UARTs, RTC, fw_cfg, virtio), mapped with 2 MiB blocks.
pub const DEVICE_REGION: core::ops::Range<usize> = 0x0800_0000..0x0A20_0000;

/// virtio's MMIO transports: 32 slots of 0x200 bytes from here.
pub const VIRTIO_MMIO: usize = 0x0a00_0000;
pub const VIRTIO_SLOTS: usize = 32;

/// Slot `i`'s interrupt (SPI 16 + i).
pub fn virtio_interrupt(slot: usize) -> u32 {
    48 + slot as u32
}

/// The slot whose interrupt is SPI `intid` ([`virtio_interrupt`]).
pub(crate) fn virtio_slot(intid: u32) -> usize {
    intid as usize - 48
}

/// The host's real time from QEMU's PL031 real-time clock (`virt`'s at
/// 0x0901_0000), in seconds since 1970.
pub fn rtc_unix_secs() -> u64 {
    // SAFETY: the PL031's data register, device memory the kernel maps.
    (unsafe { core::ptr::read_volatile(0x0901_0000 as *const u32) }) as u64
}

/// QEMU's firmware configuration device on `virt`: MMIO.
pub(crate) mod fw_cfg {
    const BASE: usize = 0x0902_0000;
    const DATA: *mut u8 = BASE as *mut u8;
    const SELECTOR: *mut u16 = (BASE + 8) as *mut u16;

    pub(crate) fn select(key: u16) {
        // SAFETY: the device's selector register (big-endian), mapped as
        // device memory (mmu::DEVICE_REGION).
        unsafe { SELECTOR.write_volatile(key.to_be()) };
    }

    pub(crate) fn read(out: &mut [u8]) {
        for b in out {
            // SAFETY: the device's data register: each read gives the next byte.
            *b = unsafe { DATA.read_volatile() };
        }
    }
}

/// The call `frame` makes: AArch64's syscalls are the ones handlers
/// serve (x86_64 translates its own, `arch/x86_64/legacy.rs`).
pub(crate) fn translate(frame: &mut trap::TrapFrame) -> Option<crate::syscall::Native> {
    Some(crate::syscall::Native {
        nr: frame.syscall_nr(),
        args: frame.syscall_args(),
        finish: None,
    })
}

/// The name programs see (`AT_PLATFORM`, `uname`'s machine).
pub const PLATFORM: &str = "aarch64";
/// The ELF header's `e_machine` of programs this kernel runs (`EM_AARCH64`).
pub const ELF_MACHINE: u16 = 183;

/// The index of the calling core (0 is the boot core), from TPIDR_EL1,
/// which boot sets.
#[inline]
pub fn core_index() -> usize {
    let i: usize;
    // SAFETY: reading a system register has no effect.
    unsafe { asm!("mrs {}, tpidr_el1", out(reg) i, options(nomem, nostack, preserves_flags)) };
    i
}

/// One turn of a wait for another core (a lock, a reply): every wait in
/// the kernel spins with this. AArch64 needs nothing more than the hint:
/// another core's TLB invalidation is broadcast by the hardware.
#[inline]
pub fn spin() {
    core::hint::spin_loop();
}

/// Waits for an interrupt (or returns at once if one is pending).
#[inline]
pub fn wait_for_interrupt() {
    // SAFETY: waits; no memory or state changes.
    unsafe { asm!("wfi", options(nomem, nostack)) };
}

/// The counter's ticks since boot, and its frequency in Hz (the generic
/// timer's virtual counter).
#[inline]
pub fn counter() -> (u64, u64) {
    let (count, freq): (u64, u64);
    // SAFETY: barrier and counter reads only.
    unsafe {
        asm!("isb", "mrs {}, cntvct_el0", out(reg) count, options(nomem, nostack));
        asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack));
    }
    (count, freq)
}

/// PSCI call `function` with arguments `args` (x1..x3), through QEMU's
/// conduit, HVC; returns x0. Every PSCI call goes through here: the
/// registers the SMC Calling Convention (v1.0) lets the callee change,
/// x0..x3 (results) and x4..x17, are declared changed. v1.1 keeps
/// x4..x17, but which one the hypervisor follows isn't known.
///
/// # Safety
///
/// `function` and `args` must be a PSCI call that touches no memory the
/// kernel uses (`CPU_ON` starts a core at the address given).
pub(crate) unsafe fn psci(function: u32, args: [u64; 3]) -> i64 {
    let ret: i64;
    // SAFETY: the caller's; the clobbers are the convention's.
    unsafe {
        asm!(
            "hvc #0",
            inout("x0") function as u64 => ret,
            inout("x1") args[0] => _,
            inout("x2") args[1] => _,
            inout("x3") args[2] => _,
            out("x4") _, out("x5") _, out("x6") _, out("x7") _,
            out("x8") _, out("x9") _, out("x10") _, out("x11") _,
            out("x12") _, out("x13") _, out("x14") _, out("x15") _,
            out("x16") _, out("x17") _,
            options(nomem, nostack),
        )
    };
    ret
}

/// Powers the machine off (PSCI `SYSTEM_OFF`); QEMU exits.
pub fn power_off() -> ! {
    // SAFETY: SYSTEM_OFF takes no arguments and doesn't return.
    unsafe { psci(0x8400_0008, [0; 3]) };
    loop {
        // SAFETY: waits; no memory or state changes.
        unsafe { asm!("wfe", options(nomem, nostack)) };
    }
}

/// The program's thread pointer (TPIDR_EL0) on this core.
#[inline]
pub fn thread_pointer() -> u64 {
    let v: u64;
    // SAFETY: reading a system register has no effect.
    unsafe { asm!("mrs {}, tpidr_el0", out(reg) v, options(nomem, nostack)) };
    v
}

/// Sets the program's thread pointer (TPIDR_EL0) on this core.
#[inline]
pub fn set_thread_pointer(v: ThreadPointer) {
    // SAFETY: TPIDR_EL0 is the program's thread pointer: writing it affects
    // only the program.
    unsafe { asm!("msr tpidr_el0, {}", in(reg) v.get(), options(nomem, nostack)) };
}

/// True if the thread pointer may be `v` ([`ThreadPointer::new`]):
/// always, TPIDR_EL0 takes any value.
pub(crate) fn valid_thread_pointer(_v: u64) -> bool {
    true
}

/// Orders this core's page-table writes before its later reads of other
/// cores' state (which roots they have loaded).
#[inline]
pub fn barrier() {
    // SAFETY: a barrier only.
    unsafe { asm!("dsb ish", options(nostack)) };
}

/// Makes this core's page-table writes visible to the table walker.
#[inline]
pub fn sync_tables() {
    // SAFETY: barriers only.
    unsafe { asm!("dsb ishst", "isb", options(nostack)) };
}

/// Drops the TLB entries for the pages at `vas` of the current space: here,
/// and on the cores `others` (a bit each). Reaching any other core is a
/// broadcast to all: the inner-shareable invalidation, done by the
/// hardware.
pub fn invalidate_pages(vas: impl Iterator<Item = usize>, others: u64) {
    let everywhere = others != 0;
    // SAFETY: TLB maintenance only.
    unsafe {
        asm!("dsb ishst", options(nostack));
        for va in vas {
            let page = (va >> 12) as u64;
            if everywhere {
                asm!("tlbi vaae1is, {}", in(reg) page, options(nostack));
            } else {
                asm!("tlbi vaae1, {}", in(reg) page, options(nostack));
            }
        }
        asm!("dsb ish", "isb", options(nostack));
    }
}

/// Drops every TLB entry: here, and on the cores `others` (a bit each), as
/// [`invalidate_pages`] does.
pub fn invalidate_all(others: u64) {
    // SAFETY: TLB maintenance only.
    unsafe {
        if others != 0 {
            asm!("dsb ishst", "tlbi vmalle1is", "dsb ish", "isb", options(nostack));
        } else {
            asm!("dsb ishst", "tlbi vmalle1", "dsb ish", "isb", options(nostack));
        }
    }
}

/// Loads root table `root` (TTBR0). There are no ASIDs, so it forgets the
/// old table's translations, and any instructions cached for its
/// addresses: code the kernel copies without [`sync_icache`] (an
/// `mremap`'s pages) is fetched afresh by any core that runs it.
///
/// # Safety
/// `root` must map the kernel's code, stack and RAM as the current one
/// does.
pub unsafe fn load_root(root: usize) {
    // SAFETY: the caller's.
    unsafe {
        asm!(
            // The root published before this core flushes its TLB and
            // walks the table.
            "dsb ish",
            "msr ttbr0_el1, {}",
            "isb",
            "tlbi vmalle1",
            "dsb ish",
            "ic iallu",
            "dsb ish",
            "isb",
            in(reg) root,
            options(nostack),
        );
    }
}


/// The CPU features programs may use, as Linux tells them (`AT_HWCAP`,
/// `AT_HWCAP2`). They are derived from the ID registers as Linux does
/// (`arch/arm64/kernel/cpufeature.c`), so they are exactly what this CPU
/// has: QEMU's emulated Cortex-A72, or the host's CPU under a hypervisor.
///
/// Only features that need nothing from the kernel are listed. Left out:
/// SVE and SME (their registers would need saving); pointer
/// authentication, BTI and MTE (they need kernel setup); the event stream
/// (not configured); `CPUID` (Linux emulates EL0 reads of ID registers, we
/// don't); RNDR (randomness the kernel doesn't control).
pub fn hwcaps() -> (u64, u64) {
    let isar0 = id_reg!("id_aa64isar0_el1");
    let isar1 = id_reg!("id_aa64isar1_el1");
    let pfr0 = id_reg!("id_aa64pfr0_el1");
    let pfr1 = id_reg!("id_aa64pfr1_el1");
    let mmfr2 = id_reg!("id_aa64mmfr2_el1");
    // A 4-bit field at `shift`.
    let field = |reg: u64, shift: u32| (reg >> shift) & 0xf;
    let (fp, asimd) = (field(pfr0, 16), field(pfr0, 20)); // 0xf: absent
    let mut hw = 0u64;
    let mut set = |bit: u32, on: bool| hw |= (on as u64) << bit;
    set(0, fp != 0xf); // FP
    set(1, asimd != 0xf); // ASIMD
    set(3, field(isar0, 4) >= 1); // AES
    set(4, field(isar0, 4) >= 2); // PMULL
    set(5, field(isar0, 8) >= 1); // SHA1
    set(6, field(isar0, 12) >= 1); // SHA2
    set(7, field(isar0, 16) >= 1); // CRC32
    set(8, field(isar0, 20) >= 2); // ATOMICS (LSE)
    set(9, fp == 1); // FPHP
    set(10, asimd == 1); // ASIMDHP
    set(12, field(isar0, 28) >= 1); // ASIMDRDM
    set(13, field(isar1, 12) >= 1); // JSCVT
    set(14, field(isar1, 16) >= 1); // FCMA
    set(15, field(isar1, 20) >= 1); // LRCPC
    set(16, field(isar1, 0) >= 1); // DCPOP
    set(17, field(isar0, 32) >= 1); // SHA3
    set(18, field(isar0, 36) >= 1); // SM3
    set(19, field(isar0, 40) >= 1); // SM4
    set(20, field(isar0, 44) >= 1); // ASIMDDP
    set(21, field(isar0, 12) >= 2); // SHA512
    set(23, field(isar0, 48) >= 1); // ASIMDFHM
    set(24, field(pfr0, 48) >= 1); // DIT
    set(25, field(mmfr2, 32) >= 1); // USCAT
    set(26, field(isar1, 20) >= 2); // ILRCPC
    set(27, field(isar0, 52) >= 1); // FLAGM
    set(28, field(pfr1, 4) >= 2); // SSBS
    set(29, field(isar1, 36) >= 1); // SB
    let mut hw2 = 0u64;
    let mut set2 = |bit: u32, on: bool| hw2 |= (on as u64) << bit;
    set2(0, field(isar1, 0) >= 2); // DCPODP
    set2(7, field(isar0, 52) >= 2); // FLAGM2
    set2(8, field(isar1, 32) >= 1); // FRINT
    set2(13, field(isar1, 52) >= 1); // I8MM
    set2(14, field(isar1, 44) >= 1); // BF16
    set2(15, field(isar1, 48) >= 1); // DGH
    (hw, hw2)
}

/// Turns the MMU on with the kernel's table `root`, and leaves the
/// registers for the other cores, which turn theirs on before running Rust
/// (`boot`). Also lets EL0 read the counters.
///
/// # Safety
/// Boot, one core, before any program: `root` maps the kernel's code,
/// stack, RAM and devices.
pub(crate) unsafe fn enable_mmu(root: usize) {
    #[allow(clippy::identity_op)] // attribute 1 spelled out, though it's 0
    let mair: u64 = 0xff | (0x00 << 8); // 0: normal write-back, 1: device nGnRnE
    let tcr: u64 = 16            // T0SZ: 48-bit VA
        | (1 << 8)               // IRGN0: write-back
        | (1 << 10)              // ORGN0: write-back
        | (3 << 12)              // SH0: inner shareable
        | (1 << 23)              // EPD1: no TTBR1 walks
        | (2 << 30)              // TG1: 4 KiB (must be valid even if unused)
        | (2 << 32); // IPS: 40-bit PA
    let sctlr: u64 = 0x30d0_0800 // RES1 bits
        | (1 << 0)               // M: MMU on
        | (1 << 2)               // C: data cache
        | (1 << 3)               // SA: SP alignment check EL1
        | (1 << 4)               // SA0: SP alignment check EL0
        | (1 << 12)              // I: instruction cache
        | (1 << 14)              // DZE: EL0 may use DC ZVA
        | (1 << 15)              // UCT: EL0 may read CTR_EL0
        | (1 << 16)              // nTWI: EL0 WFI does not trap
        | (1 << 18)              // nTWE: EL0 WFE does not trap
        | (1 << 26); // UCI: EL0 cache maintenance
    // For the other cores, which turn their MMU on before running Rust
    // (`boot`). Written with the MMU off, so to RAM itself, where they
    // read it with theirs off.
    // SAFETY: boot, one core: no other reference to BOOT_REGS.
    unsafe { *core::ptr::addr_of_mut!(BOOT_REGS) = BootRegs([mair, tcr, root as u64, sctlr]) };
    // SAFETY: boot, before any program: system registers for the
    // translation regime this module set up above (tables built, identity
    // map in place).
    unsafe {
        asm!(
            "msr mair_el1, {mair}",
            "msr tcr_el1, {tcr}",
            "msr ttbr0_el1, {ttbr}",
            "isb",
            "tlbi vmalle1",
            "dsb ish",
            "isb",
            "msr sctlr_el1, {sctlr}",
            "isb",
            // Let EL0 read the counters (CNTVCT/CNTPCT).
            "mov {tmp}, #3",
            "msr cntkctl_el1, {tmp}",
            mair = in(reg) mair,
            tcr = in(reg) tcr,
            ttbr = in(reg) root,
            sctlr = in(reg) sctlr,
            tmp = out(reg) _,
            options(nostack),
        );
    }
}

/// MAIR, TCR, TTBR0 (the kernel's table) and SCTLR, as the boot core set
/// them up, for the other cores (`boot`).
#[repr(C, align(64))]
pub(crate) struct BootRegs([u64; 4]);
#[unsafe(no_mangle)]
pub(crate) static mut BOOT_REGS: BootRegs = BootRegs([0; 4]);


/// Writes `start..end` from the data cache back to RAM, so that an observer
/// reading physical memory directly (the host, via QEMU) sees it.
pub fn clean_dcache(start: usize, end: usize) {
    // SAFETY: cache maintenance on lines the caller's range covers; it
    // changes no data.
    each_dcache_line(start, end, |a| unsafe {
        asm!("dc cvac, {}", in(reg) a, options(nostack))
    });
    // SAFETY: a barrier only.
    unsafe { asm!("dsb sy", options(nostack)) };
}

/// Makes freshly written code in `start..end` visible to instruction fetch.
/// Only the maintenance the CPU needs, as `CTR_EL0` says (and Linux does):
/// with IDC, instruction fetch sees the data cache, so no line is cleaned
/// to the point of unification; with DIC, the instruction cache keeps up
/// by itself. Apple's CPUs under HVF have IDC, not DIC. The instruction
/// cache is invalidated whole: per line, a page's 64 lines cost more than
/// that (measured on a copy-on-write fault: ~300 ns against ~120).
pub fn sync_icache(start: usize, end: usize) {
    let ctr: u64;
    // SAFETY: reading CTR_EL0 has no effect.
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack)) };
    if ctr & CTR_IDC == 0 {
        // SAFETY: cache maintenance on lines the caller's range covers; it
        // changes no data.
        each_dcache_line(start, end, |a| unsafe {
            asm!("dc cvau, {}", in(reg) a, options(nostack))
        });
    }
    // SAFETY: barriers only.
    unsafe { asm!("dsb ish", options(nostack)) };
    if ctr & CTR_DIC == 0 {
        // SAFETY: an instruction-cache invalidation and a barrier only.
        unsafe { asm!("ic ialluis", "dsb ish", options(nostack)) };
    }
    // SAFETY: a barrier only.
    unsafe { asm!("isb", options(nostack)) };
}

/// `CTR_EL0.IDC`: cleaning the data cache isn't needed for instruction
/// fetch to see data.
const CTR_IDC: u64 = 1 << 28;
/// `CTR_EL0.DIC`: invalidating the instruction cache isn't needed.
const CTR_DIC: u64 = 1 << 29;

/// Calls `op` with each data-cache line's address in `start..end`. None
/// for an empty range, whose pointer may be dangling (an empty slice's).
fn each_dcache_line(start: usize, end: usize, op: impl Fn(usize)) {
    if start >= end {
        return;
    }
    let ctr: u64;
    // SAFETY: reading CTR_EL0 has no effect.
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack)) };
    let line = 4usize << ((ctr >> 16) & 0xf);
    let mut a = start & !(line - 1);
    while a < end {
        op(a);
        a += line;
    }
}
