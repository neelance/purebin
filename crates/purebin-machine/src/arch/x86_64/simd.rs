//! x86_64's FP/SIMD registers (x87, SSE, and AVX where the CPU has it:
//! the state components `boot` enabled), saved and restored with
//! `xsave`/`xrstor` for [`crate::simd`]. The kernel's target
//! (`x86_64-unknown-none`) is soft float without SSE.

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

/// The FP/SIMD registers into `to`.
pub(crate) fn save(to: &mut FpState) {
    __purebin_fp_save(to);
}

/// `from` as the FP/SIMD registers (an earlier save, or `FpState::ZERO`).
pub(crate) fn load(from: &FpState) {
    __purebin_fp_load(from);
}
