//! The kernel's stacks, one per core: boot, setup and idle hooks run on
//! the boot core's, and every trap starts on its core's. Each has a guard
//! page below it, left unmapped, and is painted so the summary can tell how
//! much was used.

use core::{ptr, slice};

use crate::cores::{self, MAX_CORES};
use crate::mmu;
use crate::trap::TrapFrame;

/// Where a trap's frame goes: at the top of the core's stack.
pub(crate) const FRAME_SIZE: usize = size_of::<TrapFrame>();

/// The boot core's stack: boot, setup and idle hooks run on it, and every
/// trap from a program on that core starts here. The other cores' stacks
/// are as big, from RAM at boot ([`alloc_stacks`]). `mmu::init` leaves
/// the guard page below each unmapped, so an overflow faults instead of
/// silently overwriting what is below. A big struct built on one can
/// overflow it (a debug build makes several copies): initialize such
/// values in place, as `ProgramState::init` does.
#[repr(C, align(4096))]
pub(crate) struct TrapStack {
    guard: [u8; 4096],
    stack: [u8; STACK_SIZE],
}
const STACK_SIZE: usize = 256 << 10;
pub(crate) static mut TRAP_STACK: TrapStack = TrapStack {
    guard: [0; 4096],
    stack: [0; STACK_SIZE],
};
/// Where boot starts on it: below the frame
/// [`enter_user`](crate::trap::enter_user) writes at the top.
pub(crate) const BOOT_SP_OFFSET: usize = size_of::<TrapStack>() - FRAME_SIZE;

/// Each core's stack (its guard page's address), by core index.
static mut STACKS: [usize; MAX_CORES] = [0; MAX_CORES];

/// Where exceptions taken in the kernel itself run (always fatal), so they
/// don't use the stack that may have just overflowed: 16 KiB per core.
#[repr(C, align(16))]
struct EmergencyStack([u8; MAX_CORES << 14]);
#[unsafe(no_mangle)]
static mut __purebin_emergency_stack: EmergencyStack = EmergencyStack([0; MAX_CORES << 14]);
/// The top of core `core`'s emergency stack.
#[allow(dead_code)] // AArch64's vectors find it by symbol
pub(crate) fn emergency_top(core: usize) -> usize {
    (&raw const __purebin_emergency_stack) as usize + ((core + 1) << 14)
}

/// Each core's sp when it took an exception itself (set by the vectors).
#[unsafe(no_mangle)]
pub(crate) static mut __purebin_fault_sp: [u64; MAX_CORES] = [0; MAX_CORES];

/// What fills the unused part of the trap stacks, for [`stack_peak`].
const PAINT: u64 = 0x5a5a_a5a5_5a5a_a5a5;

fn stacks() -> &'static [usize] {
    // SAFETY: written at boot only, before other cores start.
    let all: &[usize; MAX_CORES] = unsafe { &*ptr::addr_of!(STACKS) };
    &all[..cores::count()]
}

/// The boot core's stack, and RAM for the other cores' (`n` in all), each
/// a guard page and the stack. At boot, before `mmu::init`, which unmaps
/// the guard pages.
pub(crate) fn alloc_stacks(n: usize) {
    // SAFETY: boot, one core: no other reference to STACKS.
    let stacks = unsafe { &mut *ptr::addr_of_mut!(STACKS) };
    stacks[0] = (&raw const TRAP_STACK) as usize;
    for s in stacks.iter_mut().take(n).skip(1) {
        *s = mmu::boot_alloc(size_of::<TrapStack>());
    }
}

/// The stacks' guard pages.
pub(crate) fn stack_guards() -> impl Iterator<Item = usize> {
    stacks().iter().copied()
}

/// The top of core `core`'s stack.
pub(crate) fn stack_top(core: usize) -> usize {
    stacks()[core] + size_of::<TrapStack>()
}

/// The most of a trap stack ever used, in bytes, the deepest of the
/// cores', judged by the paint left.
pub fn stack_peak() -> usize {
    let peak = |guard: usize| {
        let base = guard + 4096;
        // SAFETY: a trap stack above its guard page: `STACK_SIZE` bytes,
        // read as words. Only the bottom, never in use while this runs
        // (it isn't this core's, or this call runs at its top).
        let words = unsafe { slice::from_raw_parts(base as *const u64, STACK_SIZE / 8) };
        let untouched = words.iter().take_while(|&&w| w == PAINT).count() * 8;
        STACK_SIZE - untouched
    };
    stack_guards().map(peak).max().unwrap_or(0)
}

/// A trap stack's size in bytes.
pub const fn stack_size() -> usize {
    STACK_SIZE
}

/// Paints the boot core's stack below `sp` (where boot runs now), leaving
/// 1 KiB for the caller.
pub(crate) fn paint_boot(sp: usize) {
    let base = (&raw mut TRAP_STACK) as usize + 4096;
    let words = (sp - 1024 - base) / 8;
    // SAFETY: the stack below what this call uses (1 KiB under `sp`), above
    // the guard page: no live data is there during boot.
    for w in unsafe { slice::from_raw_parts_mut(base as *mut u64, words) } {
        *w = PAINT;
    }
}

/// Paints the other cores' stacks, before they start.
pub(crate) fn paint_stacks() {
    for &guard in stacks().iter().skip(1) {
        // SAFETY: a stack of a core that hasn't started, above its guard
        // page.
        let words =
            unsafe { slice::from_raw_parts_mut((guard + 4096) as *mut u64, STACK_SIZE / 8) };
        words.fill(PAINT);
    }
}
