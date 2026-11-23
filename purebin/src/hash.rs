//! SHA-256, for content hashes: read tracking and the action cache. The
//! only place the kernel computes one.
//!
//! With the CPU's SHA-2 instructions (found in `ID_AA64ISAR0_EL1`; QEMU's
//! `cortex-a72` and Apple's chips have them), the block function below
//! does the work, inside [`simd::with`](crate::simd::with) since it uses
//! vector registers. Without them, the `sha2` crate does (its software
//! backend: on bare metal it can't detect the CPU's features itself, and
//! forcing its hardware backend would enable vector instructions in the
//! whole kernel). Debug builds check once that both agree.

use core::sync::atomic::{AtomicU8, Ordering::Relaxed};

/// An incremental SHA-256.
pub enum Sha256 {
    Hardware { state: [u32; 8], buf: [u8; 64], filled: usize, len: u64 },
    Software(sha2::Sha256),
}

const H0: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];

impl Sha256 {
    pub fn new() -> Sha256 {
        if has_sha2_instructions() {
            Sha256::Hardware { state: H0, buf: [0; 64], filled: 0, len: 0 }
        } else {
            use sha2::Digest;
            Sha256::Software(sha2::Sha256::new())
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        match self {
            Sha256::Software(h) => {
                use sha2::Digest;
                h.update(data);
            }
            Sha256::Hardware { state, buf, filled, len } => {
                *len += data.len() as u64;
                if *filled > 0 {
                    let n = (64 - *filled).min(data.len());
                    buf[*filled..*filled + n].copy_from_slice(&data[..n]);
                    *filled += n;
                    data = &data[n..];
                    if *filled < 64 {
                        return;
                    }
                    crate::simd::with(|| unsafe { compress(state, core::slice::from_ref(buf)) });
                    *filled = 0;
                }
                let (blocks, rest) = data.as_chunks::<64>();
                if !blocks.is_empty() {
                    crate::simd::with(|| unsafe { compress(state, blocks) });
                }
                buf[..rest.len()].copy_from_slice(rest);
                *filled = rest.len();
            }
        }
    }

    pub fn finish(self) -> [u8; 32] {
        match self {
            Sha256::Software(h) => {
                use sha2::Digest;
                h.finalize().into()
            }
            Sha256::Hardware { mut state, mut buf, filled, len } => {
                // Padding: 0x80, zeros, the length in bits (big-endian).
                buf[filled] = 0x80;
                buf[filled + 1..].fill(0);
                let mut blocks = [buf, [0; 64]];
                let n = if filled + 1 > 56 { 2 } else { 1 };
                blocks[n - 1][56..].copy_from_slice(&(len * 8).to_be_bytes());
                crate::simd::with(|| unsafe { compress(&mut state, &blocks[..n]) });
                let mut out = [0; 32];
                for (o, w) in out.chunks_exact_mut(4).zip(state) {
                    o.copy_from_slice(&w.to_be_bytes());
                }
                out
            }
        }
    }
}

/// The SHA-256 of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finish()
}

/// True if the CPU has SHA-256 instructions (checked once; in debug
/// builds, also checked against the `sha2` crate).
fn has_sha2_instructions() -> bool {
    static KNOWN: AtomicU8 = AtomicU8::new(0); // 0: not yet, 1: no, 2: yes
    match KNOWN.load(Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    let isar0: u64;
    unsafe { core::arch::asm!("mrs {}, id_aa64isar0_el1", out(reg) isar0, options(nomem, nostack)) };
    let yes = (isar0 >> 12) & 0xf >= 1; // SHA2 field: SHA256H, SHA256H2, SHA256SU0, SHA256SU1
    KNOWN.store(if yes { 2 } else { 1 }, Relaxed);
    if yes && cfg!(debug_assertions) {
        self_check();
    }
    yes
}

/// Panics unless the hardware path matches `sha2` (lengths around the
/// block and padding boundaries, fed whole and in pieces).
fn self_check() {
    use sha2::Digest;
    let data: alloc::vec::Vec<u8> = (0..1000u32).map(|i| (i * 7 + i / 13) as u8).collect();
    for len in [0, 1, 3, 55, 56, 57, 63, 64, 65, 119, 120, 128, 129, 1000] {
        let want: [u8; 32] = sha2::Sha256::digest(&data[..len]).into();
        let mut whole = Sha256::Hardware { state: H0, buf: [0; 64], filled: 0, len: 0 };
        whole.update(&data[..len]);
        let mut pieces = Sha256::Hardware { state: H0, buf: [0; 64], filled: 0, len: 0 };
        for chunk in data[..len].chunks(37) {
            pieces.update(chunk);
        }
        assert!(whole.finish() == want && pieces.finish() == want, "hash: SHA-256 instructions disagree with sha2 at {len} bytes");
    }
}

/// The SHA-256 block function with the CPU's SHA-2 instructions (in
/// assembly: enabling vector features for a Rust function isn't allowed
/// on the soft-float target). The same steps as the `sha2` crate's
/// `aarch64` backend (MIT/Apache-2.0, itself adapted from mbedtls).
/// Uses v0..v5 and v16..v19: call it inside `simd::with`.
unsafe fn compress(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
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

/// SHA-512 (the `sha2` crate, its software backend): npm's package
/// integrity hashes.
pub fn sha512(data: &[u8]) -> [u8; 64] {
    use sha2::Digest;
    sha2::Sha512::digest(data).into()
}

/// SHA-1: only for formats that name things by it (npm's cache index
/// lines), never for checking content.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bits = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 80];
        for (i, word) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..20 => ((b & c) | (!b & d), 0x5A827999),
                20..40 => (b ^ c ^ d, 0x6ED9EBA1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, x) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}
