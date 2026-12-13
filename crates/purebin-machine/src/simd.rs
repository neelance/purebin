//! FP/SIMD registers in the kernel. Traps don't save the program's FP/SIMD
//! registers: the kernel builds for a soft-float target and normally never
//! touches them. Kernel code that does use them (hardware SHA-256 in
//! [`hash`](crate::hash)) runs inside [`with`], which saves the program's
//! registers around it; thread switches save and restore them
//! ([`save_program`], [`load_program`]). Which registers they are, and the
//! instructions that save them, are the architecture's (`arch::simd`).
//!
//! `cargo xtask test` checks every kernel for FP/SIMD instructions outside
//! the functions allowed to have them (`FP_ALLOWED` in xtask). A
//! dependency that picks a SIMD backend at run time is set to its software
//! one in `.cargo/config.toml` (`sha2`'s).

pub(crate) use crate::arch::simd::FpState;
use crate::arch::simd::{load, save};

/// Runs `f`, which may use FP/SIMD registers, keeping the program's intact.
/// `f` must not block or switch threads: it runs between a trap and the
/// return to the program.
pub fn with<R>(f: impl FnOnce() -> R) -> R {
    let mut saved = FpState::ZERO;
    save(&mut saved);
    let r = f();
    load(&saved);
    r
}

/// The running program's FP/SIMD registers into `to` (thread switch).
pub(crate) fn save_program(to: &mut FpState) {
    save(to);
}

/// `from` as the running program's FP/SIMD registers (thread switch).
pub(crate) fn load_program(from: &FpState) {
    load(from);
}
