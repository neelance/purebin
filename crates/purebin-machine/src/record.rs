//! Records a kernel holds for xtask (`host_dir!`, `outbound!`, ...): a
//! fixed-size `#[repr(C)]` struct per kind, in a section per kind
//! (`.purebin_<kind>`, gathered by `linker.ld`), that xtask reads from the
//! image and the kernel uses as a typed handle. Helpers to declare and
//! fill them.

use core::str;

/// Declares a record of type `$ty` in section `$section` and gives
/// `&'static` to it: `purebin_machine::record!(".purebin_outbound", HostOutbound,
/// HostOutbound::new(host, port))`. Other crates' macros expand to
/// `::purebin_machine::record!(..)` at their call site, so a crate using
/// them depends on purebin-machine (every kernel does: `entry!`).
#[macro_export]
macro_rules! record {
    ($section:literal, $ty:ty, $value:expr) => {{
        // A section of its own and no #[used]: the record is linked
        // exactly when this code is (linker.ld gathers the sections).
        #[unsafe(link_section = concat!($section, ".", module_path!(), ".", line!(), ".", column!()))]
        static RECORD: $ty = $value;
        ::core::hint::black_box(&RECORD)
    }};
}

/// `s` in a NUL-padded field of `N` bytes (at most `N` bytes: checked by
/// the caller, with its own message).
pub const fn padded<const N: usize>(s: &str) -> [u8; N] {
    let (b, mut out, mut i) = (s.as_bytes(), [0u8; N], 0);
    while i < b.len() {
        out[i] = b[i];
        i += 1;
    }
    out
}

/// A NUL-padded field as a string.
pub fn unpadded(field: &[u8]) -> &str {
    str::from_utf8(&field[..field.iter().position(|&b| b == 0).unwrap_or(field.len())])
        .unwrap_or("?")
}

/// `prefix` and 16 hex digits of an FNV-1a hash of `parts` (NUL between
/// them), NUL-padded: a name derived from where a record was declared.
pub const fn hashed_name<const N: usize>(prefix: &[u8], parts: &[&[u8]]) -> [u8; N] {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut p = 0;
    while p < parts.len() {
        if p > 0 {
            hash = (hash ^ 0).wrapping_mul(0x0000_0100_0000_01b3);
        }
        let mut i = 0;
        while i < parts[p].len() {
            hash = (hash ^ parts[p][i] as u64).wrapping_mul(0x0000_0100_0000_01b3);
            i += 1;
        }
        p += 1;
    }
    let mut out = [0u8; N];
    let mut i = 0;
    while i < prefix.len() {
        out[i] = prefix[i];
        i += 1;
    }
    let mut d = 0;
    while d < 16 {
        let nibble = ((hash >> (60 - 4 * d)) & 0xf) as u8;
        out[prefix.len() + d] = if nibble < 10 {
            b'0' + nibble
        } else {
            b'a' + nibble - 10
        };
        d += 1;
    }
    out
}
