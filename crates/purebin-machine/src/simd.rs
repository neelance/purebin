//! FP/SIMD registers in the kernel. Traps don't save the program's
//! FP/SIMD registers (q0..q31, FPCR, FPSR): the kernel builds for the
//! soft-float target and normally never touches them. Kernel code that
//! does use them (hardware SHA-256 in [`hash`](crate::hash)) runs inside
//! [`with`], which saves the program's registers around it.
//!
//! `cargo xtask test` checks every kernel for FP/SIMD instructions outside
//! the functions allowed to have them (`FP_ALLOWED` in xtask). A
//! dependency that picks a SIMD backend at run time is set to its software
//! one in `.cargo/config.toml` (`sha2`'s).
//!
//! With the cargo feature `fp_every_trap` (`cargo xtask run --fp-save-always`),
//! every trap saves and restores them instead and [`with`] does nothing: a
//! diagnostic. If a crash goes away with it, kernel code clobbering a
//! program's registers is the suspect.

use crate::cores::{self, MAX_CORES};

/// The layout the assembly below writes: q0..q31, then FPCR and FPSR.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub(crate) struct FpState {
    pub(crate) q: [u128; 32],
    pub(crate) fpcr: u64,
    pub(crate) fpsr: u64,
}

impl FpState {
    pub(crate) const ZERO: FpState = FpState {
        q: [0; 32],
        fpcr: 0,
        fpsr: 0,
    };
}

/// True if every trap saves the program's FP/SIMD registers.
pub const EVERY_TRAP: bool = cfg!(feature = "fp_every_trap");

/// With `fp_every_trap`: the running program's registers, saved at trap
/// entry and restored at return (`trap.rs`), one area per core.
#[unsafe(no_mangle)]
pub(crate) static mut __purebin_trap_fp: [FpState; MAX_CORES] = [FpState::ZERO; MAX_CORES];

// While a trap is handled, the FP/SIMD registers still hold the program's
// values. Thread switches and `with` save and restore them here.
core::arch::global_asm!(
    r#"
.arch_extension fp
.arch_extension simd
.text
.global __purebin_fp_save
__purebin_fp_save:
    stp     q0, q1, [x0, #0]
    stp     q2, q3, [x0, #32]
    stp     q4, q5, [x0, #64]
    stp     q6, q7, [x0, #96]
    stp     q8, q9, [x0, #128]
    stp     q10, q11, [x0, #160]
    stp     q12, q13, [x0, #192]
    stp     q14, q15, [x0, #224]
    stp     q16, q17, [x0, #256]
    stp     q18, q19, [x0, #288]
    stp     q20, q21, [x0, #320]
    stp     q22, q23, [x0, #352]
    stp     q24, q25, [x0, #384]
    stp     q26, q27, [x0, #416]
    stp     q28, q29, [x0, #448]
    stp     q30, q31, [x0, #480]
    mrs     x1, fpcr
    mrs     x2, fpsr
    add     x3, x0, #512
    stp     x1, x2, [x3]
    ret

.global __purebin_fp_load
__purebin_fp_load:
    ldp     q0, q1, [x0, #0]
    ldp     q2, q3, [x0, #32]
    ldp     q4, q5, [x0, #64]
    ldp     q6, q7, [x0, #96]
    ldp     q8, q9, [x0, #128]
    ldp     q10, q11, [x0, #160]
    ldp     q12, q13, [x0, #192]
    ldp     q14, q15, [x0, #224]
    ldp     q16, q17, [x0, #256]
    ldp     q18, q19, [x0, #288]
    ldp     q20, q21, [x0, #320]
    ldp     q22, q23, [x0, #352]
    ldp     q24, q25, [x0, #384]
    ldp     q26, q27, [x0, #416]
    ldp     q28, q29, [x0, #448]
    ldp     q30, q31, [x0, #480]
    add     x3, x0, #512
    ldp     x1, x2, [x3]
    msr     fpcr, x1
    msr     fpsr, x2
    ret
"#
);

const _: () = assert!(size_of::<FpState>() == 528);

unsafe extern "C" {
    fn __purebin_fp_save(fp: *mut FpState);
    fn __purebin_fp_load(fp: *const FpState);
}

/// Runs `f`, which may use FP/SIMD registers, keeping the program's intact.
/// `f` must not block or switch threads: it runs between a trap and the
/// return to the program.
pub fn with<R>(f: impl FnOnce() -> R) -> R {
    if EVERY_TRAP {
        return f(); // saved at trap entry already
    }
    let mut saved = FpState::ZERO;
    // SAFETY: `saved` is an `FpState`, the area the assembly writes.
    unsafe { __purebin_fp_save(&mut saved) };
    let r = f();
    // SAFETY: `saved` holds what `__purebin_fp_save` wrote just above.
    unsafe { __purebin_fp_load(&saved) };
    r
}

/// The running program's FP/SIMD registers into `to` (thread switch).
pub(crate) fn save_program(to: &mut FpState) {
    if EVERY_TRAP {
        // SAFETY: the calling core's area: its trap entry wrote the
        // registers there, and nothing writes them while this reads.
        *to = unsafe { (*core::ptr::addr_of!(__purebin_trap_fp))[cores::index()] };
    } else {
        // SAFETY: `to` is an `FpState`, the area the assembly writes.
        unsafe { __purebin_fp_save(to) };
    }
}

/// `from` as the running program's FP/SIMD registers (thread switch).
pub(crate) fn load_program(from: &FpState) {
    if EVERY_TRAP {
        // SAFETY: the calling core's area: its trap exit reads them from
        // there, not while this writes.
        unsafe { (*core::ptr::addr_of_mut!(__purebin_trap_fp))[cores::index()] = *from };
    } else {
        // SAFETY: `from` is an `FpState`, the area the assembly reads.
        unsafe { __purebin_fp_load(from) };
    }
}
