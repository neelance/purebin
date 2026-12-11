//! SHA-256's block function with the CPU's instructions, for
//! `crate::hash`: none on x86_64 yet (SHA-NI would be), so `hash` uses its
//! software one.

/// True if the CPU's SHA-256 instructions are used: never, yet.
pub(crate) fn available() -> bool {
    false
}

/// Never called: [`available`] is false.
///
/// # Safety
/// None needed; it panics.
pub(crate) unsafe fn compress(_state: &mut [u32; 8], _blocks: &[[u8; 64]]) {
    unreachable!("x86_64 has no SHA-256 instructions in use")
}
