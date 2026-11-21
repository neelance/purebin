//! Smoke test: the library boots, prints to the UART, logs and exits.

#![no_std]
#![no_main]

use purebin::{klog, println};

purebin::entry!(main);

fn main() {
    klog!("smoke test running at EL{}", purebin::arch::current_el());
    println!("hello from purebin");
}
