//! Static Rust std test program: args/env, collections, heap, time, panics.

use std::collections::HashMap;
use std::time::Instant;

fn main() {
    let start = Instant::now();
    println!("Hello from Rust std!");

    let args: Vec<String> = std::env::args().collect();
    println!("args = {args:?}");
    println!("GREETING = {:?}", std::env::var("GREETING").ok());

    // HashMap seeds its hasher from getrandom.
    let mut counts: HashMap<char, usize> = HashMap::new();
    for c in "the quick brown fox jumps over the lazy dog".chars().filter(|c| c.is_alphabetic()) {
        *counts.entry(c).or_default() += 1;
    }
    let mut top: Vec<_> = counts.into_iter().filter(|&(_, n)| n > 1).collect();
    top.sort();
    println!("repeated letters = {top:?}");

    // A few MiB of heap: exercises musl's malloc (brk and mmap).
    let big: Vec<u64> = (0..500_000).collect();
    println!("sum = {}", big.iter().sum::<u64>());

    let caught = std::panic::catch_unwind(|| panic!("deliberate panic"));
    println!("panic caught: {}", caught.is_err());

    println!("float = {:.3}", (2.0f64).sqrt());
    println!("clock ok: {}", start.elapsed().as_secs() < 5);
}
