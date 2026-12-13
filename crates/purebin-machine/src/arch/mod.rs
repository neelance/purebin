//! What differs between the CPU architectures a kernel is built for: one
//! module per architecture, the one for the target re-exported here. Each
//! has the same items: boot, traps and the trap frame ([`trap`]), the
//! interrupt controller and timer ([`irq`]), the console ([`uart`]),
//! saving the FP/SIMD registers ([`simd`]), the syscall numbers ([`nr`])
//! and the translation of the syscalls AArch64 doesn't have (x86_64's
//! `open`, `poll`, `fork`) to those handlers serve,
//! page-table entries ([`pte`]), the Linux signal frame ([`signal`]),
//! SHA-256 with the CPU's instructions, the machine's layout (RAM,
//! devices, virtio slots and their interrupts), its real-time clock, the
//! ELF machine and platform name, the hardware capabilities a program is
//! told (`hwcaps`), powering off, and the small operations below (the
//! core's index, waiting for an interrupt, the counter, TLB and cache
//! maintenance, the program's thread pointer). The rest of the crate
//! uses only these, so a second architecture is a second module.
//!
//! The Linux ABI's other differences (struct layouts) are with what uses
//! them: `crate::signal`, and `purebin_posix`.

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
