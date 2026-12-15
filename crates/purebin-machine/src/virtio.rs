//! virtio devices through the `virtio-drivers` crate: the glue it needs (a
//! [`Hal`] for DMA memory), and finding devices on QEMU `virt`'s MMIO
//! transports: slots of 0x200 bytes (`arch::VIRTIO_MMIO`, `VIRTIO_SLOTS`),
//! inside the kernel's device mapping. xtask passes `-global
//! virtio-mmio.force-legacy=false`, for the modern interface.
//!
//! A device's interrupt only makes the devices due a poll: what it returns
//! (packets, the host's answers) is picked up when the kernel polls them
//! ([`Subsystem::poll`](crate::Subsystem::poll)), after acknowledging the
//! interrupts that came ([`ack_interrupts`]). Slot `i`'s interrupt is
//! `arch::virtio_interrupt(i)`.

use core::ptr;
use core::ptr::NonNull;
use core::sync::atomic::AtomicU32;
use core::sync::atomic::Ordering::Relaxed;

use virtio_drivers::transport::DeviceType;
use virtio_drivers::transport::mmio::{MmioTransport, VirtIOHeader};
use virtio_drivers::{BufferDirection, PhysAddr};

use crate::irq;
use crate::mmu::{self, PAGE_SIZE};

const MMIO_BASE: usize = crate::arch::VIRTIO_MMIO;
const SLOT_SIZE: usize = 0x200;
const SLOTS: usize = crate::arch::VIRTIO_SLOTS;
/// `InterruptStatus` and `InterruptACK`.
const INTERRUPT_STATUS: usize = 0x60;
const INTERRUPT_ACK: usize = 0x64;

/// The slots a driver took, a bit each: their interrupts are enabled.
static TAKEN: AtomicU32 = AtomicU32::new(0);

/// The slots whose interrupt came since [`ack_interrupts`] last looked, a
/// bit each. A slot counts as interrupted when it's taken, in case its
/// line was raised before its interrupt was enabled.
static INTERRUPTED: AtomicU32 = AtomicU32::new(0);

/// Slot `slot`'s interrupt came (`irq`).
pub(crate) fn interrupted(slot: usize) {
    INTERRUPTED.fetch_or(1 << slot, Relaxed);
}

/// Acknowledges the interrupts that came: each device lowers its line,
/// and raises it again (a new edge, `irq::enable_device`) for what it
/// returns after this. Before the drivers look at their queues, so nothing
/// they return goes unannounced. A device whose interrupt didn't come
/// isn't touched: its registers are emulated by the hypervisor's process,
/// and an access costs microseconds (a poll with no interrupt, a program's
/// change to a connection the kernel serves, reaches none). Under the
/// kernel lock.
pub(crate) fn ack_interrupts() {
    let mut came = INTERRUPTED.swap(0, Relaxed) & TAKEN.load(Relaxed);
    while came != 0 {
        let base = MMIO_BASE + came.trailing_zeros() as usize * SLOT_SIZE;
        came &= came - 1;
        // SAFETY: a taken slot's registers, device memory mapped by
        // `mmu::init`; acknowledging changes only its interrupt status.
        unsafe {
            let status = ptr::read_volatile((base + INTERRUPT_STATUS) as *const u32);
            if status != 0 {
                ptr::write_volatile((base + INTERRUPT_ACK) as *mut u32, status);
            }
        }
    }
}

/// DMA memory for the drivers: whole pages from [`mmu::alloc_contiguous`].
/// Kernel RAM is identity-mapped, so its addresses are physical ones.
pub struct Hal;

// SAFETY: DMA memory is whole zeroed pages from `mmu::alloc_contiguous`, at
// addresses that are both physical and the kernel's, kept until
// `dma_dealloc`; MMIO addresses are mapped as device memory.
unsafe impl virtio_drivers::Hal for Hal {
    fn dma_alloc(pages: usize, _direction: BufferDirection) -> (PhysAddr, NonNull<u8>) {
        let addr =
            mmu::alloc_contiguous(pages * PAGE_SIZE).expect("out of memory for virtio buffers");
        (addr as PhysAddr, NonNull::new(addr as *mut u8).unwrap())
    }

    unsafe fn dma_dealloc(paddr: PhysAddr, _vaddr: NonNull<u8>, pages: usize) -> i32 {
        mmu::free_contiguous(paddr as usize, pages * PAGE_SIZE);
        0
    }

    unsafe fn mmio_phys_to_virt(paddr: PhysAddr, _size: usize) -> NonNull<u8> {
        NonNull::new(paddr as *mut u8).unwrap()
    }

    unsafe fn share(buffer: NonNull<[u8]>, _direction: BufferDirection) -> PhysAddr {
        buffer.as_ptr() as *mut u8 as PhysAddr
    }

    unsafe fn unshare(_paddr: PhysAddr, _buffer: NonNull<[u8]>, _direction: BufferDirection) {}
}

/// A device on one of the MMIO slots, not yet owned by a driver.
pub struct Slot {
    base: usize,
}

impl Slot {
    /// A byte of the device's configuration space (e.g. a MAC address),
    /// read without taking the device.
    pub fn config(&self, off: usize) -> u8 {
        // SAFETY: the slot's configuration space, device memory mapped by
        // `mmu::init`; reading it takes nothing from the device.
        unsafe { ptr::read_volatile((self.base + 0x100 + off) as *const u8) }
    }

    /// Takes the device: its transport, for a driver. Dropping the
    /// transport resets the device.
    pub fn transport(self) -> MmioTransport<'static> {
        let i = (self.base - MMIO_BASE) / SLOT_SIZE;
        if TAKEN.fetch_or(1 << i, Relaxed) & 1 << i == 0 {
            interrupted(i);
            irq::enable_device(crate::arch::virtio_interrupt(i));
        }
        let header = NonNull::new(self.base as *mut VirtIOHeader).unwrap();
        // SAFETY: the slot is device memory in the kernel's device mapping,
        // and a slot is taken once (drivers keep their transports).
        unsafe { MmioTransport::new(header, SLOT_SIZE) }.expect("virtio-mmio: bad device")
    }
}

/// The slots of all devices of type `kind`, in slot order. It only reads
/// their identification registers: making a transport for a slot and
/// dropping it would reset a device another driver is using.
pub fn devices(kind: DeviceType) -> impl Iterator<Item = Slot> {
    (0..SLOTS)
        .map(|i| Slot {
            base: MMIO_BASE + i * SLOT_SIZE,
        })
        .filter(move |s| {
            // SAFETY: a slot's registers, device memory mapped by
            // `mmu::init`; reading them doesn't change the device.
            let reg = |off: usize| unsafe { ptr::read_volatile((s.base + off) as *const u32) };
            // Magic "virt", and the device ID (0: no device in the slot).
            reg(0) == 0x7472_6976 && reg(8) == kind as u32
        })
}
