//! Randomness. Shortcut: deterministic. The same program produces the same
//! "random" bytes on every run, so test output (e.g. HashMap order) is stable.

use crate::args::UserPtr;
use crate::handler;
use core::sync::atomic::{AtomicU64, Ordering};

static STATE: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);

fn next() -> u64 {
    // xorshift64*
    let mut x = STATE.load(Ordering::Relaxed);
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    STATE.store(x, Ordering::Relaxed);
    x.wrapping_mul(0x2545_f491_4f6c_dd1d)
}

handler! {
    /// `getrandom(buf, len, flags)`: fills `buf` with pseudo-random bytes.
    pub fn getrandom_deterministic(ctx, buf: UserPtr<u8>, len: usize) -> SysResult {
        let out = buf.bytes_mut(ctx, len)?;
        for chunk in out.chunks_mut(8) {
            let r = next().to_le_bytes();
            chunk.copy_from_slice(&r[..chunk.len()]);
        }
        Ok(len as u64)
    }
}
