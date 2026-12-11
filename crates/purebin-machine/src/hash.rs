//! SHA-256, for content hashes: read tracking and the action cache. The
//! only place the kernel computes one.
//!
//! With the CPU's SHA-2 instructions (found in `ID_AA64ISAR0_EL1`; QEMU's
//! `cortex-a72` and Apple's chips have them), the block function below
//! does the work, inside [`simd::with`] since it uses vector registers.
//! Without them, the `sha2` crate's software backend does. On bare metal
//! the crate can't detect the CPU's features itself, and forcing its
//! hardware backend would enable vector instructions in the whole kernel.
//! Debug builds check once that both agree.

use alloc::string::String;
use core::slice;
use core::sync::atomic::AtomicU8;
use core::sync::atomic::Ordering::Relaxed;

use crate::simd;

/// An incremental SHA-256.
pub enum Sha256 {
    Hardware {
        state: [u32; 8],
        buf: [u8; 64],
        filled: usize,
        len: u64,
    },
    Software(sha2::Sha256),
}

const H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

impl Sha256 {
    pub fn new() -> Sha256 {
        if has_sha2_instructions() {
            Sha256::Hardware {
                state: H0,
                buf: [0; 64],
                filled: 0,
                len: 0,
            }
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
            Sha256::Hardware {
                state,
                buf,
                filled,
                len,
            } => {
                *len += data.len() as u64;
                if *filled > 0 {
                    let n = (64 - *filled).min(data.len());
                    buf[*filled..*filled + n].copy_from_slice(&data[..n]);
                    *filled += n;
                    data = &data[n..];
                    if *filled < 64 {
                        return;
                    }
                    // SAFETY: inside `simd::with`, which saves the
                    // program's FP/SIMD registers that `compress` uses.
                    simd::with(|| unsafe { crate::arch::sha256::compress(state, slice::from_ref(buf)) });
                    *filled = 0;
                }
                let (blocks, rest) = data.as_chunks::<64>();
                if !blocks.is_empty() {
                    // SAFETY: inside `simd::with`, which saves the
                    // program's FP/SIMD registers that `compress` uses.
                    simd::with(|| unsafe { crate::arch::sha256::compress(state, blocks) });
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
            Sha256::Hardware {
                mut state,
                mut buf,
                filled,
                len,
            } => {
                // Padding: 0x80, zeros, the length in bits (big-endian).
                buf[filled] = 0x80;
                buf[filled + 1..].fill(0);
                let mut blocks = [buf, [0; 64]];
                let n = if filled + 1 > 56 { 2 } else { 1 };
                blocks[n - 1][56..].copy_from_slice(&(len * 8).to_be_bytes());
                // SAFETY: inside `simd::with`, which saves the program's
                // FP/SIMD registers that `compress` uses.
                simd::with(|| unsafe { crate::arch::sha256::compress(&mut state, &blocks[..n]) });
                let mut out = [0; 32];
                for (o, w) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
                    o.copy_from_slice(&w.to_be_bytes());
                }
                out
            }
        }
    }
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

/// The SHA-256 of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finish()
}

/// True if the CPU has SHA-256 instructions. Checked once; debug builds
/// then also check the instructions against the `sha2` crate.
fn has_sha2_instructions() -> bool {
    static KNOWN: AtomicU8 = AtomicU8::new(0); // 0: not yet, 1: no, 2: yes
    match KNOWN.load(Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    let yes = crate::arch::sha256::available();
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
    // An array, not a Vec: a kernel may have no heap (`programs/hello-asm`).
    let data: [u8; 1000] = core::array::from_fn(|i| (i * 7 + i / 13) as u8);
    for len in [0, 1, 3, 55, 56, 57, 63, 64, 65, 119, 120, 128, 129, 1000] {
        let want: [u8; 32] = sha2::Sha256::digest(&data[..len]).into();
        let mut whole = Sha256::Hardware {
            state: H0,
            buf: [0; 64],
            filled: 0,
            len: 0,
        };
        whole.update(&data[..len]);
        let mut pieces = Sha256::Hardware {
            state: H0,
            buf: [0; 64],
            filled: 0,
            len: 0,
        };
        for chunk in data[..len].chunks(37) {
            pieces.update(chunk);
        }
        assert!(
            whole.finish() == want && pieces.finish() == want,
            "hash: SHA-256 instructions disagree with sha2 at {len} bytes"
        );
    }
}

/// `h` as lowercase hex digits (a hash's usual name).
pub fn hex(h: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    h.iter()
        .flat_map(|b| {
            [
                DIGITS[(b >> 4) as usize] as char,
                DIGITS[(b & 15) as usize] as char,
            ]
        })
        .collect()
}
