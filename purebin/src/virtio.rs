//! virtio over MMIO: QEMU `virt`'s transports at `0x0a00_0000` (32 slots of
//! 0x200 bytes, in the kernel's device mapping), the modern interface
//! (version 2; xtask passes `-global virtio-mmio.force-legacy=false`).
//!
//! Only what a synchronous driver needs: find a device, negotiate features,
//! set up one split virtqueue, and [`Queue::transfer`]: one request out, one
//! response back, waiting by polling (the kernel has no interrupts).

use core::ptr::{read_volatile, write_volatile};

use crate::mmu::{self, PAGE_SIZE};

const MMIO_BASE: usize = 0x0a00_0000;
const SLOT_SIZE: usize = 0x200;
const SLOTS: usize = 32;

const MAGIC: usize = 0x000;
const VERSION: usize = 0x004;
const DEVICE_ID: usize = 0x008;
const DEVICE_FEATURES: usize = 0x010;
const DEVICE_FEATURES_SEL: usize = 0x014;
const DRIVER_FEATURES: usize = 0x020;
const DRIVER_FEATURES_SEL: usize = 0x024;
const QUEUE_SEL: usize = 0x030;
const QUEUE_NUM_MAX: usize = 0x034;
const QUEUE_NUM: usize = 0x038;
const QUEUE_READY: usize = 0x044;
const QUEUE_NOTIFY: usize = 0x050;
const INTERRUPT_STATUS: usize = 0x060;
const INTERRUPT_ACK: usize = 0x064;
const STATUS: usize = 0x070;
const QUEUE_DESC: usize = 0x080;
const QUEUE_DRIVER: usize = 0x090;
const QUEUE_DEVICE: usize = 0x0a0;
const CONFIG: usize = 0x100;

const ACKNOWLEDGE: u32 = 1;
const DRIVER: u32 = 2;
const DRIVER_OK: u32 = 4;
const FEATURES_OK: u32 = 8;

/// The device speaks the modern interface (required).
pub const F_VERSION_1: u64 = 1 << 32;

/// A virtio device on one of the MMIO slots.
pub struct Device {
    base: usize,
}

impl Device {
    /// All devices of type `device_id` (e.g. 9: 9P transport), in slot order.
    pub fn all(device_id: u32) -> impl Iterator<Item = Device> {
        (0..SLOTS).map(|i| Device { base: MMIO_BASE + i * SLOT_SIZE }).filter(move |d| {
            d.read(MAGIC) == 0x7472_6976 && d.read(VERSION) == 2 && d.read(DEVICE_ID) == device_id
        })
    }

    fn read(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }

    fn write(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    /// A byte of the device's configuration space.
    pub fn config(&self, off: usize) -> u8 {
        unsafe { read_volatile((self.base + CONFIG + off) as *const u8) }
    }

    /// Resets the device, negotiates `features` (plus [`F_VERSION_1`]) and
    /// sets up queue 0. Panics if the device doesn't play along: a setup
    /// mistake, not something a program can cause.
    pub fn init(self, features: u64) -> Queue {
        self.write(STATUS, 0);
        self.write(STATUS, ACKNOWLEDGE | DRIVER);
        self.write(DEVICE_FEATURES_SEL, 0);
        let mut offered = self.read(DEVICE_FEATURES) as u64;
        self.write(DEVICE_FEATURES_SEL, 1);
        offered |= (self.read(DEVICE_FEATURES) as u64) << 32;
        let wanted = (features | F_VERSION_1) & offered;
        assert!(wanted & F_VERSION_1 != 0, "virtio device without VERSION_1");
        self.write(DRIVER_FEATURES_SEL, 0);
        self.write(DRIVER_FEATURES, wanted as u32);
        self.write(DRIVER_FEATURES_SEL, 1);
        self.write(DRIVER_FEATURES, (wanted >> 32) as u32);
        self.write(STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK);
        assert!(self.read(STATUS) & FEATURES_OK != 0, "virtio device refused the features");

        self.write(QUEUE_SEL, 0);
        let size = self.read(QUEUE_NUM_MAX).min(8) as u16;
        assert!(size >= 2, "virtio queue too small");
        self.write(QUEUE_NUM, size as u32);
        // One page: descriptors at 0, the driver ("avail") ring at 0x100,
        // the device ("used") ring at 0x200.
        let page = mmu::alloc_contiguous(PAGE_SIZE).expect("out of memory for a virtio queue");
        let (desc, avail, used) = (page, page + 0x100, page + 0x200);
        for (reg, addr) in [(QUEUE_DESC, desc), (QUEUE_DRIVER, avail), (QUEUE_DEVICE, used)] {
            self.write(reg, addr as u32);
            self.write(reg + 4, (addr >> 32) as u32);
        }
        self.write(QUEUE_READY, 1);
        self.write(STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK | DRIVER_OK);
        Queue { dev: self, size, desc, avail, used, last_used: 0 }
    }
}

/// A device's queue 0, used one request at a time.
pub struct Queue {
    dev: Device,
    size: u16,
    desc: usize,
    avail: usize,
    used: usize,
    last_used: u16,
}

impl Queue {
    /// The device that owns the queue (e.g. for its configuration).
    pub fn device(&self) -> &Device {
        &self.dev
    }

    /// Sends `out` (the device reads it) and lets the device fill `inp`;
    /// waits for the device to finish. Returns how many bytes it wrote.
    /// Both buffers must be in kernel RAM (identity-mapped, so their
    /// addresses are physical ones).
    pub fn transfer(&mut self, out: &[u8], inp: &mut [u8]) -> usize {
        const NEXT: u16 = 1;
        const WRITE: u16 = 2;
        unsafe {
            let d = self.desc as *mut u8;
            write_volatile(d as *mut u64, out.as_ptr() as u64);
            write_volatile(d.add(8) as *mut u32, out.len() as u32);
            write_volatile(d.add(12) as *mut u16, NEXT);
            write_volatile(d.add(14) as *mut u16, 1);
            let d1 = d.add(16);
            write_volatile(d1 as *mut u64, inp.as_mut_ptr() as u64);
            write_volatile(d1.add(8) as *mut u32, inp.len() as u32);
            write_volatile(d1.add(12) as *mut u16, WRITE);
            write_volatile(d1.add(14) as *mut u16, 0);

            let idx = read_volatile((self.avail + 2) as *const u16);
            write_volatile((self.avail + 4 + 2 * (idx % self.size) as usize) as *mut u16, 0);
            core::arch::asm!("dsb sy", options(nostack));
            write_volatile((self.avail + 2) as *mut u16, idx.wrapping_add(1));
            core::arch::asm!("dsb sy", options(nostack));
            self.dev.write(QUEUE_NOTIFY, 0);

            while read_volatile((self.used + 2) as *const u16) == self.last_used {
                core::hint::spin_loop();
            }
            core::arch::asm!("dsb sy", options(nostack));
            let slot = self.used + 4 + 8 * (self.last_used % self.size) as usize;
            let len = read_volatile((slot + 4) as *const u32) as usize;
            self.last_used = self.last_used.wrapping_add(1);
            self.dev.write(INTERRUPT_ACK, self.dev.read(INTERRUPT_STATUS));
            len
        }
    }
}
