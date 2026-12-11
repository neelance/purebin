//! Kernel arguments: named values given when the kernel is started, for
//! inputs that must not change the kernel image. A git commit to check out
//! is one: a new image would miss every cached run.
//!
//! ```ignore
//! let rev = purebin_machine::kernel_arg!("rev").unwrap_or("master");
//! let rev = purebin_machine::kernel_arg!("rev", tracked).unwrap_or("master"); // see below
//! ```
//!
//! `cargo xtask run <program> rev=main` passes them. xtask accepts only
//! names the kernel declares (records in its `.purebin_kernel_args`
//! section). It gives them to QEMU's fw_cfg device as the file
//! `opt/purebin/args`, one `name=value` line each, which the kernel reads
//! over MMIO. What a value means is the harness's code.
//!
//! The values given aren't part of the kernel's identity, but they are part
//! of every cached run's key (`purebin_cache`), as they may change what a
//! run does. The exception is an argument declared `tracked`,
//! `kernel_arg!("rev", tracked)`: its value reaches runs only through
//! tracked inputs (a git checkout's tree, whose reads are in the key), so
//! cached runs are shared across its values.
//!
//! `xtask test` passes none: a harness's default is what its test checks.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::record;

/// A declared argument: the record xtask finds in the kernel image.
#[repr(C)]
pub struct KernelArg {
    name: [u8; 32],
}

impl KernelArg {
    /// The record for argument `name`: at most 31 bytes of letters, digits,
    /// `-` and `_`.
    pub const fn new(name: &str) -> KernelArg {
        let n = name.as_bytes();
        assert!(
            !n.is_empty() && n.len() < 32,
            "kernel_arg!: a name of 1 to 31 bytes"
        );
        let mut i = 0;
        while i < n.len() {
            assert!(
                n[i].is_ascii_alphanumeric() || n[i] == b'-' || n[i] == b'_',
                "kernel_arg!: letters, digits, - and _"
            );
            i += 1;
        }
        KernelArg {
            name: record::padded(name),
        }
    }

    fn name(&self) -> &str {
        record::unpadded(&self.name)
    }

    /// The value given for this argument, if any.
    pub fn get(&self) -> Option<&'static str> {
        let name = self.name();
        given().iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
    }

    /// As [`get`](Self::get), for an argument declared `tracked`, which
    /// [`keyed`] leaves out.
    pub fn get_tracked(&'static self) -> Option<&'static str> {
        // SAFETY: the kernel lock: the kernel never runs concurrently with itself.
        unsafe { (*core::ptr::addr_of_mut!(TRACKED)).push(self.name()) };
        self.get()
    }
}

/// Arguments declared `tracked`, recorded as their declarations run.
static mut TRACKED: Vec<&'static str> = Vec::new();

/// The arguments given at boot that are part of cached runs' keys: all
/// but those declared `tracked`, as `name=value`, sorted.
pub fn keyed() -> Vec<String> {
    // SAFETY: as for TRACKED.
    let tracked = unsafe { &*core::ptr::addr_of!(TRACKED) };
    let mut keyed: Vec<String> = given()
        .iter()
        .filter(|(n, _)| !tracked.contains(n))
        .map(|(n, v)| alloc::format!("{n}={v}"))
        .collect();
    keyed.sort();
    keyed
}

/// Declares a kernel argument named `$name` and returns its value, `None`
/// if it wasn't given. Its value is part of every cached run's key, unless
/// declared `kernel_arg!("rev", tracked)` ([`kernel_args`](crate::kernel_args)).
#[macro_export]
macro_rules! kernel_arg {
    ($name:literal) => {{
        $crate::record!(
            ".purebin_kernel_args",
            $crate::kernel_args::KernelArg,
            $crate::kernel_args::KernelArg::new($name)
        )
        .get()
    }};
    ($name:literal, tracked) => {{
        $crate::record!(
            ".purebin_kernel_args",
            $crate::kernel_args::KernelArg,
            $crate::kernel_args::KernelArg::new($name)
        )
        .get_tracked()
    }};
}

/// The arguments given, read once from fw_cfg.
fn given() -> &'static [(&'static str, &'static str)] {
    static mut GIVEN: Option<&'static [(&'static str, &'static str)]> = None;
    // SAFETY: the kernel lock: the kernel never runs concurrently with itself.
    unsafe {
        if let Some(g) = GIVEN {
            return g;
        }
        let text = fw_cfg::file(b"opt/purebin/args").unwrap_or_default();
        let text = crate::leak_str(&text);
        let pairs: Vec<(&'static str, &'static str)> =
            text.lines().filter_map(|l| l.split_once('=')).collect();
        let g: &'static [(&'static str, &'static str)] = Box::leak(pairs.into_boxed_slice());
        GIVEN = Some(g);
        g
    }
}

/// A file xtask gives the kernel through fw_cfg (`opt/purebin/...`), like
/// the arguments. It says how this boot is set up, e.g. the network
/// (`purebin-net`). `None` if there is none.
#[doc(hidden)]
pub fn from_host(name: &[u8]) -> Option<Vec<u8>> {
    fw_cfg::file(name)
}

/// QEMU's firmware configuration device on `virt` (MMIO): named files the
/// host gives the guest.
pub(crate) mod fw_cfg {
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
    pub(super) fn file(name: &[u8]) -> Option<Vec<u8>> {
        let size = open(name)?;
        let mut data = alloc::vec![0u8; size];
        read(&mut data);
        Some(data)
    }

    /// Up to `out.len()` bytes of the file named `name`, without the heap
    /// (a kernel may have none): how many, if the host gave it.
    pub(crate) fn file_into(name: &[u8], out: &mut [u8]) -> Option<usize> {
        let n = open(name)?.min(out.len());
        read(&mut out[..n]);
        Some(n)
    }

    /// Selects the file named `name` for reading: its size, if the host
    /// gave one.
    fn open(name: &[u8]) -> Option<usize> {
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
                return Some(size);
            }
        }
        None
    }
}
