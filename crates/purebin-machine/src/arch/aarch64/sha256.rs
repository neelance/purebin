//! SHA-256's block function with the CPU's SHA-2 instructions, for
//! `crate::hash`.

/// True if the CPU has the SHA-256 instructions (ID_AA64ISAR0_EL1's SHA2
/// field: SHA256H, SHA256H2, SHA256SU0, SHA256SU1).
pub(crate) fn available() -> bool {
    let isar0 = id_reg!("id_aa64isar0_el1");
    (isar0 >> 12) & 0xf >= 1
}

/// The SHA-256 block function with the CPU's SHA-2 instructions. It's in
/// assembly because enabling vector features for a Rust function isn't
/// allowed on the soft-float target. It takes the same steps as the `sha2`
/// crate's `aarch64` backend (MIT/Apache-2.0, itself adapted from mbedtls).
/// It uses v0..v5 and v16..v19: call it inside `simd::with`.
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
.arch_extension simd
.arch_extension sha2
.text
.balign 4
// x0: the state (8 words), x1: the data, x2: how many 64-byte blocks.
.global __purebin_sha256_blocks
__purebin_sha256_blocks:
    cbz     x2, 3f
    adrp    x3, __purebin_sha256_k
    add     x3, x3, :lo12:__purebin_sha256_k
    ld1     {{v0.4s, v1.4s}}, [x0]
2:
    ld1     {{v16.16b, v17.16b, v18.16b, v19.16b}}, [x1], #64
    rev32   v16.16b, v16.16b
    rev32   v17.16b, v17.16b
    rev32   v18.16b, v18.16b
    rev32   v19.16b, v19.16b
    mov     v2.16b, v0.16b
    mov     v3.16b, v1.16b
    mov     x4, x3
    // Four rounds with message words \msg: abcd in v0, efgh in v1.
    .macro rnd4 msg
    ld1     {{v4.4s}}, [x4], #16
    add     v4.4s, v4.4s, \msg\().4s
    mov     v5.16b, v0.16b
    sha256h     q0, q1, v4.4s
    sha256h2    q1, q5, v4.4s
    .endm
    // The next four message words: \m0 = su1(su0(\m0, \m1), \m2, \m3).
    .macro sched m0, m1, m2, m3
    sha256su0   \m0\().4s, \m1\().4s
    sha256su1   \m0\().4s, \m2\().4s, \m3\().4s
    .endm
    rnd4 v16
    rnd4 v17
    rnd4 v18
    rnd4 v19
    .rept 3
    sched v16, v17, v18, v19
    rnd4 v16
    sched v17, v18, v19, v16
    rnd4 v17
    sched v18, v19, v16, v17
    rnd4 v18
    sched v19, v16, v17, v18
    rnd4 v19
    .endr
    .purgem rnd4
    .purgem sched
    add     v0.4s, v0.4s, v2.4s
    add     v1.4s, v1.4s, v3.4s
    subs    x2, x2, #1
    b.ne    2b
    st1     {{v0.4s, v1.4s}}, [x0]
3:
    ret

.section .rodata
.balign 16
__purebin_sha256_k:
    .word 0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5
    .word 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174
    .word 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da
    .word 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967
    .word 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85
    .word 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070
    .word 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3
    .word 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2
.text
"#
);
