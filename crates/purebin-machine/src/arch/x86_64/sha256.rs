//! SHA-256's block function with the CPU's SHA instructions (SHA-NI), for
//! `crate::hash`.

/// True if the CPU has the SHA-256 instructions, and the SSSE3 and SSE4.1
/// ones used with them (`palignr`, `pshufb`, `pblendw`).
pub(crate) fn available() -> bool {
    const SSSE3: u32 = 1 << 9;
    const SSE41: u32 = 1 << 19;
    const SHA: u32 = 1 << 29;
    let (max, ..) = super::cpuid(0, 0);
    if max < 7 {
        return false;
    }
    let (_, _, ecx, _) = super::cpuid(1, 0);
    let (_, ebx, _, _) = super::cpuid(7, 0);
    ecx & (SSSE3 | SSE41) == SSSE3 | SSE41 && ebx & SHA != 0
}

/// The SHA-256 block function with the CPU's SHA instructions. It's in
/// assembly because enabling vector features for a Rust function isn't
/// allowed on the soft-float target. It takes the steps Intel's
/// description of the instructions gives.
///
/// # Safety
/// It uses xmm0..xmm10: call it inside `simd::with`, and only if
/// [`available`].
pub(crate) unsafe fn compress(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
    // SAFETY: `state` is 8 words and `blocks` `len` whole 64-byte blocks,
    // what the assembly reads and writes; the caller saved the FP/SIMD
    // registers it uses (its contract).
    unsafe { __purebin_sha256_blocks(state.as_mut_ptr(), blocks.as_ptr().cast(), blocks.len()) }
}

unsafe extern "C" {
    fn __purebin_sha256_blocks(state: *mut u32, data: *const u8, blocks: usize);
}

core::arch::global_asm!(
    r#"
.text
.balign 16
// rdi: the state (8 words), rsi: the data, rdx: how many 64-byte blocks.
.global __purebin_sha256_blocks
__purebin_sha256_blocks:
    test    rdx, rdx
    jz      3f
    movdqa  xmm10, [rip + __purebin_sha256_swap]
    // The state as the instructions take it: abef in xmm1, cdgh in xmm2.
    movdqu  xmm1, [rdi]
    movdqu  xmm2, [rdi + 16]
    pshufd  xmm1, xmm1, 0xb1
    pshufd  xmm2, xmm2, 0x1b
    movdqa  xmm7, xmm1
    palignr xmm1, xmm2, 8
    pblendw xmm2, xmm7, 0xf0
2:
    movdqu  xmm3, [rsi]
    movdqu  xmm4, [rsi + 16]
    movdqu  xmm5, [rsi + 32]
    movdqu  xmm6, [rsi + 48]
    add     rsi, 64
    pshufb  xmm3, xmm10
    pshufb  xmm4, xmm10
    pshufb  xmm5, xmm10
    pshufb  xmm6, xmm10
    movdqa  xmm8, xmm1
    movdqa  xmm9, xmm2
    lea     rax, [rip + __purebin_sha256_k]
    // Four rounds with message words \msg.
    .macro rnd4 msg
    movdqa  xmm0, [rax]
    add     rax, 16
    paddd   xmm0, \msg
    sha256rnds2 xmm2, xmm1, xmm0
    pshufd  xmm0, xmm0, 0x0e
    sha256rnds2 xmm1, xmm2, xmm0
    .endm
    // The next four message words, in \m0.
    .macro sched m0, m1, m2, m3
    sha256msg1 \m0, \m1
    movdqa  xmm7, \m3
    palignr xmm7, \m2, 4
    paddd   \m0, xmm7
    sha256msg2 \m0, \m3
    .endm
    rnd4 xmm3
    rnd4 xmm4
    rnd4 xmm5
    rnd4 xmm6
    .rept 3
    sched xmm3, xmm4, xmm5, xmm6
    rnd4 xmm3
    sched xmm4, xmm5, xmm6, xmm3
    rnd4 xmm4
    sched xmm5, xmm6, xmm3, xmm4
    rnd4 xmm5
    sched xmm6, xmm3, xmm4, xmm5
    rnd4 xmm6
    .endr
    .purgem rnd4
    .purgem sched
    paddd   xmm1, xmm8
    paddd   xmm2, xmm9
    dec     rdx
    jnz     2b
    pshufd  xmm7, xmm1, 0x1b
    pshufd  xmm2, xmm2, 0xb1
    movdqa  xmm1, xmm7
    pblendw xmm1, xmm2, 0xf0
    palignr xmm2, xmm7, 8
    movdqu  [rdi], xmm1
    movdqu  [rdi + 16], xmm2
3:
    ret

.section .rodata
.balign 16
// Each word's bytes reversed (the message is big-endian).
__purebin_sha256_swap:
    .byte 3, 2, 1, 0, 7, 6, 5, 4, 11, 10, 9, 8, 15, 14, 13, 12
__purebin_sha256_k:
    .long 0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5
    .long 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174
    .long 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da
    .long 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967
    .long 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85
    .long 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070
    .long 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3
    .long 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2
.text
"#
);
