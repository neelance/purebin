//! Randomness: real, from a seed the host gives each boot (xtask, through
//! fw_cfg as `opt/purebin/seed`), stretched with SHA-256 in counter mode.
//! Programs get it from `getrandom`, `/dev/urandom` and `AT_RANDOM`, as on
//! Linux. Output that must be the same every run is the harness's to
//! arrange (the crate docs' principles), not the kernel's.

use core::sync::atomic::Ordering::Relaxed;
use core::sync::atomic::{AtomicU8, AtomicU64};

use crate::hash::Sha256;

/// The seed, set once at boot before anything draws.
static SEED: [AtomicU8; 32] = [const { AtomicU8::new(0) }; 32];
/// The next block's number.
static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Reads the seed. At boot, before setup: only the boot core runs. A
/// kernel started without one (not by xtask) panics.
pub(crate) fn init() {
    let mut hex = [0u8; 64];
    let n = crate::kernel_args::fw_cfg::file_into(b"opt/purebin/seed", &mut hex)
        .expect("no random seed (opt/purebin/seed): start the kernel with xtask");
    assert!(
        n == 64 && hex.iter().all(u8::is_ascii_hexdigit),
        "opt/purebin/seed: 32 bytes in hex expected"
    );
    for (i, b) in SEED.iter().enumerate() {
        let digit = |c: u8| (c as char).to_digit(16).unwrap() as u8;
        b.store(digit(hex[2 * i]) << 4 | digit(hex[2 * i + 1]), Relaxed);
    }
}

/// Fills `out` with random bytes. Any core, any context.
pub fn fill(out: &mut [u8]) {
    let seed: [u8; 32] = core::array::from_fn(|i| SEED[i].load(Relaxed));
    for chunk in out.chunks_mut(32) {
        let mut h = Sha256::new();
        h.update(&seed);
        h.update(&COUNTER.fetch_add(1, Relaxed).to_le_bytes());
        let block = h.finish();
        chunk.copy_from_slice(&block[..chunk.len()]);
    }
}
