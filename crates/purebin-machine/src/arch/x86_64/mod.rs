//! x86_64 on QEMU's `microvm` machine: what [`crate::arch`] names.
//!
//! QEMU loads the kernel's ELF and enters it in 32-bit protected mode
//! (PVH boot, [`boot`]), which switches to long mode. The machine has RAM
//! below 4 GiB and above it; the kernel's RAM is the part from 4 GiB
//! ([`RAM_START`]), so the low addresses, where programs are linked, stay
//! free (the RAM below 4 GiB serves boot only). Its devices: the local
//! APIC and the I/O APIC ([`irq`]), two 16550 UARTs ([`uart`]), the CMOS
//! real-time clock, the PIT (to measure the TSC's rate at boot), QEMU's
//! fw_cfg (ports) and `isa-debug-exit` (power off), and virtio-mmio
//! transports.

use core::arch::asm;
use core::ops::Range;
use core::sync::atomic::AtomicU64;
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release, SeqCst};

use crate::cores::MAX_CORES;
use crate::thread::ThreadPointer;

pub(crate) mod boot;
pub mod irq;
mod legacy;
pub mod nr;
pub mod pte;
pub(crate) mod sha256;
pub mod signal;
pub mod simd;
pub mod trap;
pub mod uart;

pub(crate) use legacy::translate;

/// The name programs see (`AT_PLATFORM`, `uname`'s machine).
pub const PLATFORM: &str = "x86_64";
/// The ELF header's `e_machine` of programs this kernel runs (`EM_X86_64`).
pub const ELF_MACHINE: u16 = 62;

/// The kernel's RAM starts at 4 GiB: xtask gives the machine enough that
/// `mmu::RAM_SIZE` of it is above 4 GiB.
pub const RAM_START: usize = 1 << 32;
/// Device MMIO below 4 GiB (virtio-mmio at `0xFEB0_0000`, the I/O APIC at
/// `0xFEC0_0000`, the local APIC at `0xFEE0_0000`), mapped with 2 MiB
/// blocks, uncached.
pub const DEVICE_REGION: Range<usize> = 0xFEA0_0000..0xFF00_0000;

/// `microvm`'s virtio-mmio transports: 24 slots of 0x200 bytes from here.
pub const VIRTIO_MMIO: usize = 0xFEB0_0000;
pub const VIRTIO_SLOTS: usize = 24;

/// Slot `i`'s interrupt: the I/O APIC's input `5 + i` (`microvm`'s
/// wiring, without its second I/O APIC).
pub fn virtio_interrupt(slot: usize) -> u32 {
    5 + slot as u32
}

/// The slot whose interrupt is I/O APIC input `n` ([`virtio_interrupt`]).
pub(crate) fn virtio_slot(n: u32) -> usize {
    n as usize - 5
}

/// Each core's own data, its GS base in the kernel (`swapgs` on every
/// entry from a program). The assembly uses the offsets: the core's index
/// at 0, the top of its kernel stack at 8, the program's stack pointer
/// during a syscall's entry at 16.
#[repr(C, align(64))]
pub(crate) struct PerCore {
    pub(crate) index: u64,
    pub(crate) kernel_sp: u64,
    pub(crate) user_sp: u64,
    /// Interrupts taken while the core waited in the kernel
    /// ([`wait_for_interrupt`]), for [`irq::drain`]: a bit each.
    pub(crate) pending: AtomicU64,
    /// When its timer fires (ns since boot), as last armed; `u64::MAX`
    /// once stopped or fired, 0 if not known ([`irq::timer_at`]).
    pub(crate) fires_at: AtomicU64,
}

#[allow(clippy::declare_interior_mutable_const)]
const PER_CORE_INIT: PerCore = PerCore {
    index: 0,
    kernel_sp: 0,
    user_sp: 0,
    pending: AtomicU64::new(0),
    fires_at: AtomicU64::new(u64::MAX),
};

pub(crate) static mut PER_CORE: [PerCore; MAX_CORES] = [PER_CORE_INIT; MAX_CORES];

/// The calling core's [`PerCore`].
pub(crate) fn per_core() -> &'static PerCore {
    // SAFETY: every core's GS base points at its own entry from boot on
    // (`boot`, `trap::init_core`); only `pending` and `fires_at` change
    // after that, and they're atomic.
    unsafe { &(*core::ptr::addr_of!(PER_CORE))[core_index()] }
}

/// The index of the calling core (0 is the boot core), from its
/// [`PerCore`].
#[inline]
pub fn core_index() -> usize {
    let i: usize;
    // SAFETY: GS points at the core's `PerCore` while the kernel runs.
    unsafe { asm!("mov {}, gs:[0]", out(reg) i, options(nostack, readonly, preserves_flags)) };
    i
}

/// Waits for an interrupt. The kernel runs with interrupts off; here they
/// are on for the wait (`sti` takes effect after `hlt` starts), and one
/// that comes is taken and noted for [`irq::drain`].
#[inline]
pub fn wait_for_interrupt() {
    // SAFETY: an interrupt taken in the kernel only notes itself
    // (`trap::kernel_interrupt`) and returns here.
    unsafe { asm!("sti", "hlt", "cli", options(nomem, nostack)) };
}

/// The TSC's rate in Hz, measured at boot ([`boot`]); 1 GHz until then.
static TSC_HZ: AtomicU64 = AtomicU64::new(1_000_000_000);

/// The counter's ticks since the machine started (the TSC), and its rate.
#[inline]
pub fn counter() -> (u64, u64) {
    (rdtsc(), TSC_HZ.load(Relaxed))
}

fn rdtsc() -> u64 {
    let (lo, hi): (u32, u32);
    // SAFETY: reads the time-stamp counter; `lfence` keeps it after the
    // instructions before it.
    unsafe { asm!("lfence", "rdtsc", out("eax") lo, out("edx") hi, options(nomem, nostack)) };
    (hi as u64) << 32 | lo as u64
}

/// Measures the TSC's rate against the PIT (1.193182 MHz): its channel 0
/// counts down 11932 ticks (10 ms) once, read back latched. At boot.
pub(crate) fn measure_tsc() {
    const PIT_HZ: u64 = 1_193_182;
    const TICKS: u16 = 11_932;
    // Channel 0, lobyte/hibyte, mode 0 (count down once), binary.
    outb(0x43, 0x30);
    outb(0x40, 0xff);
    outb(0x40, 0xff);
    let read = || {
        outb(0x43, 0x00); // latch channel 0
        let lo = inb(0x40) as u16;
        let hi = inb(0x40) as u16;
        hi << 8 | lo
    };
    let start = read();
    let t0 = rdtsc();
    while start.wrapping_sub(read()) < TICKS {}
    let t1 = rdtsc();
    TSC_HZ.store((t1 - t0) * PIT_HZ / TICKS as u64, Relaxed);
}

/// Powers the machine off: QEMU's `isa-debug-exit` device (xtask adds it
/// at port 0xf4) ends QEMU.
pub fn power_off() -> ! {
    outb(0xf4, 0);
    loop {
        // SAFETY: waits with interrupts off; nothing wakes it.
        unsafe { asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

const FS_BASE: u32 = 0xC000_0100;

/// The program's thread pointer (the FS base) on this core.
#[inline]
pub fn thread_pointer() -> u64 {
    rdmsr(FS_BASE)
}

/// Sets the program's thread pointer (the FS base) on this core.
#[inline]
pub fn set_thread_pointer(v: ThreadPointer) {
    wrmsr(FS_BASE, v.get());
}

/// True if the thread pointer may be `v` ([`ThreadPointer::new`]): an
/// address in the user half. `wrmsr` faults (in the kernel) on one that
/// isn't canonical.
pub(crate) fn valid_thread_pointer(v: u64) -> bool {
    v < 1 << 47
}

pub(crate) fn rdmsr(msr: u32) -> u64 {
    let (lo, hi): (u32, u32);
    // SAFETY: the kernel reads only MSRs this CPU has (architectural ones).
    unsafe { asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack)) };
    (hi as u64) << 32 | lo as u64
}

pub(crate) fn wrmsr(msr: u32, v: u64) {
    // SAFETY: the kernel writes only MSRs it owns (segment bases, syscall
    // entry, EFER, the local APIC's), each with a valid value.
    unsafe {
        asm!("wrmsr", in("ecx") msr, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nostack))
    };
}

pub(crate) fn outb(port: u16, v: u8) {
    // SAFETY: the kernel's own devices' ports.
    unsafe { asm!("out dx, al", in("dx") port, in("al") v, options(nomem, nostack)) };
}

pub(crate) fn outw(port: u16, v: u16) {
    // SAFETY: as above.
    unsafe { asm!("out dx, ax", in("dx") port, in("ax") v, options(nomem, nostack)) };
}

pub(crate) fn inb(port: u16) -> u8 {
    let v: u8;
    // SAFETY: as above.
    unsafe { asm!("in al, dx", in("dx") port, out("al") v, options(nomem, nostack)) };
    v
}

/// The FP/SIMD state components enabled (XCR0): x87 and SSE, and AVX
/// where the CPU has it (`trap::init_core`).
pub(crate) fn xcr0() -> u64 {
    let (lo, hi): (u32, u32);
    // SAFETY: reading XCR0; CR4.OSXSAVE is set at boot.
    unsafe { asm!("xgetbv", in("ecx") 0, out("eax") lo, out("edx") hi, options(nomem, nostack)) };
    (hi as u64) << 32 | lo as u64
}

/// `cpuid` leaf `leaf`, subleaf `sub`: (eax, ebx, ecx, edx).
pub(crate) fn cpuid(leaf: u32, sub: u32) -> (u32, u32, u32, u32) {
    let r = core::arch::x86_64::__cpuid_count(leaf, sub);
    (r.eax, r.ebx, r.ecx, r.edx)
}

/// Orders this core's page-table writes before its later reads of other
/// cores' state (which roots they have loaded): a store, then a load.
#[inline]
pub fn barrier() {
    // SAFETY: a barrier only.
    unsafe { asm!("mfence", options(nostack)) };
}

/// Makes this core's page-table writes visible to the table walker, which
/// sees them in order already.
#[inline]
pub fn sync_tables() {
    core::sync::atomic::compiler_fence(SeqCst);
}

/// Drops the TLB entries for the pages at `vas` of the current space: here,
/// and on the cores `others` (a bit each).
pub fn invalidate_pages(vas: impl Iterator<Item = usize>, others: u64) {
    for va in vas {
        // SAFETY: TLB maintenance only.
        unsafe { asm!("invlpg [{}]", in(reg) va, options(nostack)) };
    }
    shootdown(others);
}

/// Drops every TLB entry: here, and on the cores `others` (a bit each).
pub fn invalidate_all(others: u64) {
    flush_tlb();
    shootdown(others);
}

fn flush_tlb() {
    // SAFETY: reloading CR3 with its value drops every (non-global)
    // translation; the kernel's are not global.
    unsafe { asm!("mov {0}, cr3", "mov cr3, {0}", out(reg) _, options(nostack)) };
}

/// Shootdowns asked for so far: a core that has flushed its TLB after
/// reading `n` from here has done every one up to `n`.
static SHOOTDOWNS: AtomicU64 = AtomicU64::new(0);
/// The shootdowns each core has done (as [`SHOOTDOWNS`] counts them).
static SHOT: [AtomicU64; MAX_CORES] = [const { AtomicU64::new(0) }; MAX_CORES];
/// The cores that take shootdowns (bit `i`: core `i`'s local APIC is on).
static ONLINE: AtomicU64 = AtomicU64::new(0);

/// x86 has no broadcast invalidation: the TLBs of the cores `others` are
/// reached by an interrupt ([`irq::SHOOTDOWN`]), and the page tables'
/// changes may only be relied on once each of them has flushed. So this
/// waits for their answers ([`answer_shootdown`]). A core answers when it
/// takes the interrupt (in a program, or in the kernel) and in every wait
/// in the kernel ([`spin`]): one waiting for a lock this core holds
/// answers there, so two cores waiting on each other can't hang. Only the
/// cores that need it are asked: in a nested guest, waking a halted core
/// to answer takes 100-200 µs. Another core may flush too, at its next
/// wait, having seen the count move.
fn shootdown(others: u64) {
    let others = others & ONLINE.load(SeqCst);
    if others == 0 {
        return;
    }
    let n = SHOOTDOWNS.fetch_add(1, SeqCst) + 1;
    let mut ask = others;
    while ask != 0 {
        irq::shootdown(ask.trailing_zeros() as usize);
        ask &= ask - 1;
    }
    for (c, shot) in SHOT.iter().enumerate() {
        if others & 1 << c != 0 {
            while shot.load(Acquire) < n {
                spin();
            }
        }
    }
}

/// Does the shootdowns asked of the calling core since its last.
pub(crate) fn answer_shootdown() {
    let me = crate::cores::index();
    let n = SHOOTDOWNS.load(SeqCst);
    if SHOT[me].load(Relaxed) < n {
        flush_tlb();
        SHOT[me].store(n, Release);
    }
}

/// The calling core takes shootdowns from here on: its local APIC is on.
pub(crate) fn take_shootdowns() {
    let me = crate::cores::index();
    SHOT[me].store(SHOOTDOWNS.load(SeqCst), Release);
    ONLINE.fetch_or(1 << me, SeqCst);
}

/// One turn of a wait for another core (a lock, a reply): every wait in
/// the kernel spins with this, and answers a shootdown asked meanwhile
/// ([`shootdown`]).
#[inline]
pub fn spin() {
    core::hint::spin_loop();
    if SHOOTDOWNS.load(Relaxed) != SHOT[crate::cores::index()].load(Relaxed) {
        answer_shootdown();
    }
}

/// Loads root table `root` (CR3). There are no PCIDs, so it forgets the
/// old table's translations; instruction fetch is coherent with the data
/// written (the return to the program, `iretq`, serializes).
///
/// # Safety
/// `root` must map the kernel's code, stack and RAM as the current one
/// does.
pub unsafe fn load_root(root: usize) {
    // SAFETY: the caller's.
    unsafe { asm!("mov cr3, {}", in(reg) root, options(nostack)) };
}

/// Turns on the kernel's table `root` (the MMU is on since boot, with
/// boot's identity map), and leaves it for the other cores.
///
/// # Safety
/// Boot, one core, before any program: `root` maps the kernel's code,
/// stack, RAM and devices.
pub(crate) unsafe fn enable_mmu(root: usize) {
    // SAFETY: boot, one core: no other reference to BOOT_ROOT.
    unsafe { *core::ptr::addr_of_mut!(BOOT_ROOT) = root as u64 };
    // SAFETY: the caller's.
    unsafe { load_root(root) };
}

/// The kernel's table, for the other cores (`boot`).
#[unsafe(no_mangle)]
pub(crate) static mut BOOT_ROOT: u64 = 0;

/// Writes `start..end` back to RAM for an observer of physical memory
/// (the host): x86's caches are coherent with it, so nothing to do.
pub fn clean_dcache(_start: usize, _end: usize) {}

/// Makes freshly written code visible to instruction fetch: coherent on
/// x86 (the return to the program serializes).
pub fn sync_icache(_start: usize, _end: usize) {}

/// `AT_HWCAP` and `AT_HWCAP2`, as Linux gives them on x86_64: `cpuid`
/// leaf 1's EDX, and no `HWCAP2` bits (no FSGSBASE: programs change their
/// segment bases with `arch_prctl`).
pub fn hwcaps() -> (u64, u64) {
    (cpuid(1, 0).3 as u64, 0)
}

/// The host's real time from the CMOS real-time clock, in seconds since
/// 1970: read twice until both agree (an update may come between the
/// registers' reads), in BCD unless status B says binary.
pub fn rtc_unix_secs() -> u64 {
    let reg = |r: u8| {
        outb(0x70, r);
        inb(0x71)
    };
    let read = || {
        while reg(0x0a) & 0x80 != 0 {} // an update in progress
        [reg(0x00), reg(0x02), reg(0x04), reg(0x07), reg(0x08), reg(0x09), reg(0x32)]
    };
    let mut t = read();
    loop {
        let again = read();
        if again == t {
            break;
        }
        t = again;
    }
    let binary = reg(0x0b) & 0x04 != 0;
    let v = |b: u8| if binary { b as u64 } else { (b >> 4) as u64 * 10 + (b & 0xf) as u64 };
    let [sec, min, hour, day, month, year, century] = t.map(v);
    let year = if century >= 19 { century * 100 + year } else { 2000 + year };
    // Days since 1970-01-01 (the civil-from-days inverse, Howard Hinnant's).
    let (y, m) = if month <= 2 { (year - 1, month + 9) } else { (year, month - 3) };
    let era = y / 400;
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + hour * 3600 + min * 60 + sec
}

/// QEMU's firmware configuration device on x86: ports 0x510 (selector)
/// and 0x511 (data).
pub(crate) mod fw_cfg {
    pub(crate) fn select(key: u16) {
        super::outw(0x510, key);
    }

    pub(crate) fn read(out: &mut [u8]) {
        for b in out {
            *b = super::inb(0x511);
        }
    }
}
