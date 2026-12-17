//! Page-table entries: stage-1 descriptors with a 4 KiB granule. The
//! tables' shape (four levels of 512 entries, 2 MiB blocks at level 2) is
//! `mmu`'s; what the bits mean is here.

// Descriptor bits.
const VALID: u64 = 1 << 0;
const TABLE_OR_PAGE: u64 = 1 << 1;
const ATTR_NORMAL: u64 = 0 << 2; // MAIR index 0
const ATTR_DEVICE: u64 = 1 << 2; // MAIR index 1
const AP_EL0: u64 = 1 << 6;
const SH_INNER: u64 = 3 << 8;
const AF: u64 = 1 << 10;
/// `AP[2]`: read-only (at EL0 and EL1).
const AP_RO: u64 = 1 << 7;
const PXN: u64 = 1 << 53;
const UXN: u64 = 1 << 54;
/// `APTable[1]` of a table descriptor: no writes to anything under it, at
/// any level.
const AP_TABLE_RO: u64 = 1 << 62;

/// The output address's bits.
pub const ADDR_MASK: u64 = 0x0000_ffff_ffff_f000;
/// Software bit (ignored by the MMU, in table descriptors too): a
/// read-only page that shares a frame with embedded data, the first write
/// copies it; or a level-3 table several spaces point to (`mmu`).
pub const SHARED: u64 = 1 << 55;

/// A table descriptor's bits (with the next table's address).
pub const TABLE: u64 = VALID | TABLE_OR_PAGE;
/// Kernel RAM in a 2 MiB block: read/write, not executable at EL0.
pub const KERNEL_BLOCK: u64 = VALID | ATTR_NORMAL | SH_INNER | AF | UXN;
/// Kernel RAM in a 4 KiB page (a block split, for a stack's guard).
pub const KERNEL_PAGE: u64 = VALID | TABLE_OR_PAGE | ATTR_NORMAL | SH_INNER | AF | UXN;
/// Devices in a 2 MiB block: never executable.
pub const DEVICE_BLOCK: u64 = VALID | ATTR_DEVICE | AF | UXN | PXN;
/// A program's page: read/write/execute at EL0, not executable at EL1.
pub const USER_PAGE: u64 = VALID | TABLE_OR_PAGE | ATTR_NORMAL | AP_EL0 | SH_INNER | AF | PXN;

/// True if the entry maps or points to something.
#[inline]
pub fn is_valid(e: u64) -> bool {
    e & VALID != 0
}

/// True if the entry (above level 3) points to a table, not a block.
#[inline]
pub fn is_table(e: u64) -> bool {
    e & (VALID | TABLE_OR_PAGE) == VALID | TABLE_OR_PAGE
}

/// The page entry `e`, read-only.
#[inline]
pub fn read_only(e: u64) -> u64 {
    e | AP_RO
}

/// The table entry `e`, with nothing under it writable.
#[inline]
pub fn table_read_only(e: u64) -> u64 {
    e | AP_TABLE_RO
}

/// True if a program may reach the page.
#[inline]
pub fn is_user(e: u64) -> bool {
    e & AP_EL0 != 0
}

/// True if the page is writable.
#[inline]
pub fn is_writable(e: u64) -> bool {
    e & AP_RO == 0
}
