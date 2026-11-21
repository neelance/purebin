//! Smoke test: the library boots (MMU on), prints to the UART, logs and exits.
//! It runs no Linux program.

#![no_std]
#![no_main]

use purebin::{Kernel, klog, println};

purebin::entry!(setup);

fn setup(_k: &mut Kernel) {
    klog!("smoke test running at EL{}", purebin::arch::current_el());
    println!("hello from purebin");
}
