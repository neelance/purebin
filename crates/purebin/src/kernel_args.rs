//! Kernel arguments: named values given when the kernel is started, for
//! inputs that must not change the kernel image (a git commit to check
//! out: a new image would miss every cached action).
//!
//! ```ignore
//! let rev = purebin::kernel_arg!("rev").unwrap_or("master");
//! ```
//!
//! `cargo xtask run <program> rev=main` passes them; xtask accepts only
//! names the kernel declares (records in its `.purebin_kernel_args`
//! section) and gives them to QEMU's fw_cfg device as the file
//! `opt/purebin/args`, one `name=value` line each, which the kernel reads
//! over MMIO. What a value means is the harness's code; the value isn't
//! part of the kernel's identity (`purebin_host::cache`). `xtask test` passes none:
//! a harness's default is what its test checks.

use alloc::string::String;
use alloc::vec::Vec;

/// A declared argument: the record xtask finds in the kernel image.
#[repr(C)]
pub struct KernelArg {
    name: [u8; 32],
}

impl KernelArg {
    /// The record for argument `name` (at most 31 bytes: letters, digits,
    /// `-` and `_`).
    pub const fn new(name: &str) -> KernelArg {
        let n = name.as_bytes();
        assert!(!n.is_empty() && n.len() < 32, "kernel_arg!: a name of 1 to 31 bytes");
        let mut rec = KernelArg { name: [0; 32] };
        let mut i = 0;
        while i < n.len() {
            let c = n[i];
            assert!(c.is_ascii_alphanumeric() || c == b'-' || c == b'_', "kernel_arg!: letters, digits, - and _");
            rec.name[i] = c;
            i += 1;
        }
        rec
    }

    fn name(&self) -> &str {
        let n = &self.name[..self.name.iter().position(|&b| b == 0).unwrap_or(32)];
        core::str::from_utf8(n).unwrap_or("")
    }

    /// The value given for this argument, if any.
    pub fn get(&self) -> Option<&'static str> {
        let name = self.name();
        given().iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
    }
}

/// Declares a kernel argument named `$name` and returns its value
/// (`Option<&'static str>`: `None` if it wasn't given). See
/// [`kernel_args`](crate::kernel_args).
#[macro_export]
macro_rules! kernel_arg {
    ($name:literal) => {{
        // A section of its own and no #[used]: the record is linked
        // exactly when this code is (linker.ld gathers the sections).
        #[unsafe(link_section = concat!(".purebin_kernel_args.", module_path!(), ".", line!(), ".", column!()))]
        static RECORD: $crate::kernel_args::KernelArg = $crate::kernel_args::KernelArg::new($name);
        ::core::hint::black_box(&RECORD).get()
    }};
}

/// The arguments given (read once from fw_cfg).
fn given() -> &'static [(&'static str, &'static str)] {
    static mut GIVEN: Option<&'static [(&'static str, &'static str)]> = None;
    // SAFETY: one CPU, and the kernel never runs concurrently with itself.
    unsafe {
        if let Some(g) = GIVEN {
            return g;
        }
        let text = fw_cfg::file(b"opt/purebin/args").unwrap_or_default();
        let text: &'static str = alloc::boxed::Box::leak(String::from_utf8_lossy(&text).into_owned().into_boxed_str());
        let pairs: Vec<(&'static str, &'static str)> = text.lines().filter_map(|l| l.split_once('=')).collect();
        let g: &'static [(&'static str, &'static str)] = alloc::boxed::Box::leak(pairs.into_boxed_slice());
        GIVEN = Some(g);
        g
    }
}

/// A file xtask gives the kernel through fw_cfg (`opt/purebin/...`),
/// like the arguments: how this run is set up, e.g. the network
/// (`purebin-net`). `None` if there is none.
#[doc(hidden)]
pub fn from_host(name: &[u8]) -> Option<Vec<u8>> {
    fw_cfg::file(name)
}

/// QEMU's firmware configuration device on `virt` (MMIO): named files the
/// host gives the guest.
mod fw_cfg {
    use alloc::vec::Vec;

    const BASE: usize = 0x0902_0000;
    const DATA: *mut u8 = BASE as *mut u8;
    const SELECTOR: *mut u16 = (BASE + 8) as *mut u16;
    const SIGNATURE: u16 = 0x0000;
    const FILE_DIR: u16 = 0x0019;

    fn select(key: u16) {
        // SAFETY: the device's selector register (big-endian), mapped as
        // device memory (mmu::DEVICE_REGION).
        unsafe { SELECTOR.write_volatile(key.to_be()) };
    }

    fn read(out: &mut [u8]) {
        for b in out {
            // SAFETY: the device's data register: each read gives the next byte.
            *b = unsafe { DATA.read_volatile() };
        }
    }

    /// The file named `name`, if the host gave one.
    pub fn file(name: &[u8]) -> Option<Vec<u8>> {
        select(SIGNATURE);
        let mut sig = [0u8; 4];
        read(&mut sig);
        if &sig != b"QEMU" {
            return None;
        }
        select(FILE_DIR);
        let mut count = [0u8; 4];
        read(&mut count);
        for _ in 0..u32::from_be_bytes(count) {
            // size (BE u32), selector (BE u16), reserved, name (56 bytes).
            let mut entry = [0u8; 64];
            read(&mut entry);
            let size = u32::from_be_bytes(entry[0..4].try_into().unwrap()) as usize;
            let key = u16::from_be_bytes([entry[4], entry[5]]);
            let n = &entry[8..];
            if &n[..n.iter().position(|&b| b == 0).unwrap_or(56)] == name {
                select(key);
                let mut data = alloc::vec![0u8; size];
                read(&mut data);
                return Some(data);
            }
        }
        None
    }
}
