//! FP/SIMD registers in the kernel. Traps don't save the program's x87,
//! SSE and AVX registers: the kernel builds for a target without them
//! (`x86_64-unknown-none`: soft float, no SSE) and normally never touches
//! them. Kernel code that does use them runs inside [`with`], which saves
//! the program's registers around it. Thread switches save and restore
//! them with `xsave`/`xrstor`, the state components boot enabled (x87,
//! SSE, and AVX where the CPU has it: `boot`).
//!
//! `cargo xtask test` checks every kernel for FP/SIMD instructions outside
//! the functions allowed to have them (`FP_ALLOWED` in xtask).

/// An `xsave` area: the legacy region (512 bytes), the header (64), then
/// AVX's upper halves (256), within 1024 bytes.
#[repr(C, align(64))]
#[derive(Clone, Copy)]
pub(crate) struct FpState {
    pub(crate) bytes: [u8; 1024],
}

impl FpState {
    /// The registers a program starts with, as Linux's: x87's control word
    /// 0x37f and MXCSR 0x1f80 (every exception masked), everything else
    /// in its initial state (the header's bitmap 0).
    pub(crate) const ZERO: FpState = {
        let mut bytes = [0u8; 1024];
        bytes[0] = 0x7f; // FCW
        bytes[1] = 0x03;
        bytes[24] = 0x80; // MXCSR
        bytes[25] = 0x1f;
        FpState { bytes }
    };
}

/// Saves the FP/SIMD registers into `to`.
#[unsafe(no_mangle)]
#[inline(never)] // its instructions stay in it: xtask allows them there only
pub(crate) extern "C" fn __purebin_fp_save(to: *mut FpState) {
    // SAFETY: `to` is a 64-byte aligned area big enough for the enabled
    // components; every component enabled (EDX:EAX all ones).
    unsafe { core::arch::asm!("xsave64 [{}]", in(reg) to, in("eax") u32::MAX, in("edx") u32::MAX, options(nostack)) };
}

/// Loads the FP/SIMD registers from `from`.
#[unsafe(no_mangle)]
#[inline(never)] // its instructions stay in it: xtask allows them there only
pub(crate) extern "C" fn __purebin_fp_load(from: *const FpState) {
    // SAFETY: `from` holds an area `xsave` wrote, or `FpState::ZERO`.
    unsafe { core::arch::asm!("xrstor64 [{}]", in(reg) from, in("eax") u32::MAX, in("edx") u32::MAX, options(nostack)) };
}

/// Runs `f`, which may use FP/SIMD registers, keeping the program's intact.
/// `f` must not block or switch threads: it runs between a trap and the
/// return to the program.
pub fn with<R>(f: impl FnOnce() -> R) -> R {
    let mut saved = FpState::ZERO;
    __purebin_fp_save(&mut saved);
    let r = f();
    __purebin_fp_load(&saved);
    r
}

/// The running program's FP/SIMD registers into `to` (thread switch).
pub(crate) fn save_program(to: &mut FpState) {
    __purebin_fp_save(to);
}

/// `from` as the running program's FP/SIMD registers (thread switch).
pub(crate) fn load_program(from: &FpState) {
    __purebin_fp_load(from);
}
