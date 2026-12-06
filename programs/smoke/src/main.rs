//! Smoke test: the library boots (MMU on), prints to the UART, logs and exits.
//! It runs no Linux program.

#![no_std]
#![no_main]

use purebin_machine::{Kernel, klog, println};

purebin_machine::entry!(setup);

fn setup(_k: &mut Kernel) {
    klog!(
        "smoke test running at EL{}",
        purebin_machine::arch::current_el()
    );
    println!("hello from purebin");
}
