//! Small AArch64 helpers.

use core::arch::asm;

/// Current exception level (0-3).
pub fn current_el() -> u64 {
    let el: u64;
    // SAFETY: reading a system register has no effect.
    unsafe { asm!("mrs {}, CurrentEL", out(reg) el, options(nomem, nostack)) };
    (el >> 2) & 0b11
}

/// Reads ID register `$name` (assembler name or `S3_0_C0_Cn_m`).
macro_rules! id_reg {
    ($name:literal) => {{
        let v: u64;
        // SAFETY: ID registers are readable at EL1; reserved ones read as 0.
        unsafe { asm!(concat!("mrs {}, ", $name), out(reg) v, options(nomem, nostack)) };
        v
    }};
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
