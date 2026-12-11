//! Page-table entries: x86_64's 4-level paging, 4 KiB pages. The tables'
//! shape (four levels of 512 entries, 2 MiB pages at level 2) is `mmu`'s,
//! the same as AArch64's; what the bits mean is here.

const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
/// User: a program may reach it. Needed at every level for a program's
/// page.
const USER: u64 = 1 << 2;
const WRITE_THROUGH: u64 = 1 << 3;
const CACHE_DISABLE: u64 = 1 << 4;
const ACCESSED: u64 = 1 << 5;
const DIRTY: u64 = 1 << 6;
/// At level 2: a 2 MiB page, not a table.
const HUGE: u64 = 1 << 7;
const NO_EXECUTE: u64 = 1 << 63;

/// The output address's bits.
pub const ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;
/// Software bit (ignored by the MMU at every level): a read-only page that
/// shares a frame with embedded data, the first write copies it; or a
/// level-3 table several spaces point to (`mmu`).
pub const SHARED: u64 = 1 << 52;

/// A table entry's bits (with the next table's address): writable and
/// reachable by programs, which the entries below restrict.
pub const TABLE: u64 = PRESENT | WRITABLE | USER;
/// Kernel RAM in a 2 MiB page.
pub const KERNEL_BLOCK: u64 = PRESENT | WRITABLE | HUGE | ACCESSED | DIRTY;
/// Kernel RAM in a 4 KiB page (a block split, for a stack's guard).
pub const KERNEL_PAGE: u64 = PRESENT | WRITABLE | ACCESSED | DIRTY;
/// Devices in a 2 MiB page: uncached, never executable.
pub const DEVICE_BLOCK: u64 =
    PRESENT | WRITABLE | HUGE | WRITE_THROUGH | CACHE_DISABLE | ACCESSED | DIRTY | NO_EXECUTE;
/// A program's page: read/write/execute.
pub const USER_PAGE: u64 = PRESENT | WRITABLE | USER | ACCESSED | DIRTY;

/// True if the entry maps or points to something.
#[inline]
pub fn is_valid(e: u64) -> bool {
    e & PRESENT != 0
}

/// True if the entry (above level 3) points to a table, not a 2 MiB page.
#[inline]
pub fn is_table(e: u64) -> bool {
    e & (PRESENT | HUGE) == PRESENT
}

/// The page entry `e`, read-only (for the kernel too: CR0.WP is set).
#[inline]
pub fn read_only(e: u64) -> u64 {
    e & !WRITABLE
}

/// The table entry `e`, with nothing under it writable.
#[inline]
pub fn table_read_only(e: u64) -> u64 {
    e & !WRITABLE
}

/// True if a program may reach the page.
#[inline]
pub fn is_user(e: u64) -> bool {
    e & USER != 0
}

/// True if the page is writable.
#[inline]
pub fn is_writable(e: u64) -> bool {
    e & WRITABLE != 0
}
