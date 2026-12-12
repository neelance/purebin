//! Smoke test: the library boots (MMU on), prints to the UART, logs and exits.
//! It runs no Linux program.

#![no_std]
#![no_main]

use purebin_machine::{Kernel, arch, klog, println};

purebin_machine::entry!(setup);

fn setup(_k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    klog!("smoke test running on {}", arch::PLATFORM);
    println!("hello from purebin");
    core::future::ready(0)
}
