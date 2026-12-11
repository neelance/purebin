//! Randomness. By default it's deterministic: one sequence of "random"
//! bytes for the whole kernel, the same in every boot, so test output
//! (e.g. HashMap order) is stable. Programs that need real randomness,
//! such as a TLS client for its keys, get it from [`Entropy`]: QEMU's
//! `virtio-rng` device, declared with [`host_entropy!`](crate::host_entropy).

use alloc::boxed::Box;
use core::cell::RefCell;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use purebin_machine::args::UserPtr;
use purebin_machine::virtio::Hal;
use purebin_machine::{Errno, handler, virtio};

static STATE: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);

/// The stream of [`getrandom_apart`].
static APART: AtomicU64 = AtomicU64::new(0x6a09_e667_f3bc_c908);

fn next(state: &AtomicU64) -> u64 {
    // xorshift64*
    let mut x = state.load(Ordering::Relaxed);
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    state.store(x, Ordering::Relaxed);
    x.wrapping_mul(0x2545_f491_4f6c_dd1d)
}

/// Fills `out` with the deterministic pseudo-random bytes, which
/// `getrandom_deterministic` and `/dev/urandom` give.
pub(crate) fn fill_deterministic(out: &mut [u8]) {
    fill(&STATE, out);
}

fn fill(state: &AtomicU64, out: &mut [u8]) {
    for chunk in out.chunks_mut(8) {
        let r = next(state).to_le_bytes();
        chunk.copy_from_slice(&r[..chunk.len()]);
    }
}

handler! {
    /// `getrandom(buf, len, flags)`: fills `buf` with pseudo-random bytes.
    pub fn getrandom_deterministic(ctx, buf: UserPtr<u8>, len: usize) -> SysResult {
        Ok(buf.fill_from(ctx, len, |_, out| {
            fill_deterministic(out);
            Ok(out.len())
        })? as u64)
    }
}

handler! {
    /// `getrandom(buf, len, flags)`: like [`getrandom_deterministic`], from
    /// a stream of its own, for the kernel's helper programs (the
    /// dashboard's): what they draw doesn't change the bytes the programs
    /// under test get, so those stay the same whatever helpers run.
    pub fn getrandom_apart(ctx, buf: UserPtr<u8>, len: usize) -> SysResult {
        Ok(buf.fill_from(ctx, len, |_, out| {
            fill(&APART, out);
            Ok(out.len())
        })? as u64)
    }
}

/// The record saying the kernel uses the host's entropy, made by
/// [`host_entropy!`](crate::host_entropy). xtask then adds a `virtio-rng`
/// device.
#[repr(C)]
pub struct HostEntropy(u8);

impl HostEntropy {
    pub const fn new() -> HostEntropy {
        HostEntropy(1)
    }
}

impl Default for HostEntropy {
    fn default() -> Self {
        Self::new()
    }
}

/// Declares that the kernel uses real randomness from the host, for
/// [`Entropy::open`](crate::random::Entropy::open).
#[macro_export]
macro_rules! host_entropy {
    () => {{
        ::purebin_machine::record!(
            ".purebin_host_entropy",
            $crate::random::HostEntropy,
            $crate::random::HostEntropy::new()
        )
    }};
}

type Rng = virtio_drivers::device::rng::VirtIORng<
    Hal,
    virtio_drivers::transport::mmio::MmioTransport<'static>,
>;

/// Real randomness from the host (`virtio-rng`), for a program's
/// `getrandom`.
pub struct Entropy {
    rng: RefCell<Rng>,
}

impl Entropy {
    /// Connects to the random-number device, once: later calls return the
    /// same `Entropy`, as a second transport would set the device up again
    /// under the first. Panics without the device; xtask adds it.
    pub fn open(_rec: &'static HostEntropy) -> &'static Entropy {
        use core::sync::atomic::{AtomicPtr, Ordering};
        static OPENED: AtomicPtr<Entropy> = AtomicPtr::new(ptr::null_mut());
        // SAFETY: only ever a leaked `Entropy`.
        if let Some(e) = unsafe { OPENED.load(Ordering::Relaxed).as_ref() } {
            return e;
        }
        let slot = virtio::devices(virtio_drivers::transport::DeviceType::EntropySource)
            .next()
            .expect("no random-number device (start the kernel with xtask)");
        let rng = Rng::new(slot.transport()).expect("virtio-rng: device setup failed");
        let e = Box::leak(Box::new(Entropy {
            rng: RefCell::new(rng),
        }));
        OPENED.store(e, Ordering::Relaxed);
        e
    }
}

/// The handlers behind [`Entropy`]'s methods.
pub mod handlers {
    use super::*;

    handler! {
        /// `getrandom(buf, len, flags)`: up to 4096 bytes from the host's
        /// random-number device. The flags are ignored, as it never blocks
        /// long.
        pub fn getrandom(this: &Entropy, ctx, buf: UserPtr<u8>, len: usize) -> SysResult {
            let len = len.min(4096);
            let mut tmp = alloc::vec![0u8; len];
            let mut filled = 0;
            let mut rng = this.rng.borrow_mut();
            while filled < len {
                match rng.request_entropy(&mut tmp[filled..]) {
                    Ok(0) | Err(_) => return Err(Errno::EIO),
                    Ok(n) => filled += n,
                }
            }
            drop(rng);
            buf.write_from(ctx, &tmp)?;
            Ok(len as u64)
        }
    }
}
