//! FP/SIMD registers in the kernel. Traps don't save the program's
//! FP/SIMD registers (q0..q31, FPCR, FPSR): the kernel builds for the
//! soft-float target and normally never touches them. Kernel code that
//! does use them (hardware SHA-256, see [`hash`](crate::hash)) runs inside
//! [`with`], which saves the program's registers around it.
//!
//! With the cargo feature `fp_every_trap` (`cargo xtask run --fp-save-always`),
//! every trap saves and restores them instead and [`with`] does nothing: a
//! diagnostic. If a crash goes away with it, kernel code clobbering a
//! program's registers is the suspect.

/// q0..q31, FPCR, FPSR.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub(crate) struct FpState {
    pub(crate) q: [u128; 32],
    pub(crate) fpcr: u64,
    pub(crate) fpsr: u64,
}

impl FpState {
    pub(crate) const ZERO: FpState = FpState { q: [0; 32], fpcr: 0, fpsr: 0 };
}

/// True if every trap saves the program's FP/SIMD registers.
pub const EVERY_TRAP: bool = cfg!(feature = "fp_every_trap");

/// With `fp_every_trap`: the running program's registers, saved at trap
/// entry and restored at return (`trap.rs`).
#[unsafe(no_mangle)]
pub(crate) static mut __purebin_trap_fp: FpState = FpState::ZERO;

unsafe extern "C" {
    fn __purebin_fp_save(fp: *mut FpState);
    fn __purebin_fp_load(fp: *const FpState);
}

/// Runs `f`, which may use FP/SIMD registers, keeping the program's intact.
/// `f` must not block or switch threads (it runs between a trap and the
/// return to the program).
pub fn with<R>(f: impl FnOnce() -> R) -> R {
    if EVERY_TRAP {
        return f(); // saved at trap entry already
    }
    let mut saved = FpState::ZERO;
    unsafe { __purebin_fp_save(&mut saved) };
    let r = f();
    unsafe { __purebin_fp_load(&saved) };
    r
}

/// The running program's FP/SIMD registers into `to` (thread switch).
pub(crate) fn save_program(to: &mut FpState) {
    if EVERY_TRAP {
        *to = unsafe { *core::ptr::addr_of!(__purebin_trap_fp) };
    } else {
        unsafe { __purebin_fp_save(to) };
    }
}

/// `from` as the running program's FP/SIMD registers (thread switch).
pub(crate) fn load_program(from: &FpState) {
    if EVERY_TRAP {
        unsafe { *core::ptr::addr_of_mut!(__purebin_trap_fp) = *from };
    } else {
        unsafe { __purebin_fp_load(from) };
    }
}
