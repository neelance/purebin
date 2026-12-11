//! What differs between the CPU architectures a kernel is built for: one
//! module per architecture, the one for the target re-exported here. Each
//! has the same items: boot, traps and the trap frame ([`trap`]), the
//! interrupt controller and timer ([`irq`]), the console ([`uart`]),
//! saving the FP/SIMD registers ([`simd`]), the syscall numbers ([`nr`]),
//! page-table entries ([`pte`]), and the small operations below (the
//! core's index, waiting for an interrupt, the counter, TLB and cache
//! maintenance, the program's thread pointer). The rest of the crate
//! uses only these, so a second architecture is a second module.
//!
//! The Linux ABI's differences (struct layouts, signal frames) are with
//! what uses them: `signal`, and `purebin_posix`.

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
compile_error!("purebin's kernel isn't written for this architecture (arch/ has aarch64, x86_64)");

#[cfg(target_arch = "aarch64")]
mod aarch64;
#[cfg(target_arch = "aarch64")]
pub use aarch64::*;

#[cfg(target_arch = "x86_64")]
mod x86_64;
#[cfg(target_arch = "x86_64")]
pub use self::x86_64::*;
