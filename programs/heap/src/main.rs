//! Test of the kernel heap (`purebin_machine::heap`): runs no Linux
//! program, only kernel code in `setup` that allocates, frees and reuses
//! memory. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::vec::Vec;
use core::alloc::Layout;

use purebin_machine::{Failure, Kernel, heap, println};

purebin_machine::entry!(setup);

fn setup(_k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let base = heap::stats().in_use;

    // Box, String, formatting.
    let b = Box::new(42u64);
    let s: String = format!("{} and {}", "small", *b * 2);
    println!("box {} string \"{s}\"", *b);

    // A freed block of the same size class is reused.
    let first = Box::into_raw(Box::new([7u8; 100]));
    // SAFETY: `first` came from `Box::into_raw` and is freed once.
    unsafe { drop(Box::from_raw(first)) };
    let second = Box::into_raw(Box::new([9u8; 100]));
    println!("small block reused: {}", first == second);
    // SAFETY: `second` came from `Box::into_raw` and is freed once.
    unsafe { drop(Box::from_raw(second)) };

    // A Vec growing from small blocks to pages, then freed.
    let mut v: Vec<u32> = Vec::new();
    for i in 0..100_000 {
        v.push(i);
    }
    let sum: u64 = v.iter().map(|&x| x as u64).sum();
    println!("vec of {} has sum {sum}", v.len());
    let pages_at = v.as_ptr();
    drop(v);
    // Freed pages are reused, first fit: the lowest freed run (one the Vec
    // grew out of, or its last), not never-used RAM above them all.
    let w: Vec<u8> = Vec::with_capacity(8192);
    println!("pages reused: {}", w.as_ptr() as usize <= pages_at as usize);
    drop(w);

    // Rc and Weak.
    let rc = Rc::new(String::from("shared"));
    let weak: Weak<String> = Rc::downgrade(&rc);
    let rc2 = Rc::clone(&rc);
    println!(
        "rc count {} weak upgrade {:?}",
        Rc::strong_count(&rc),
        weak.upgrade().as_deref().map(|s| s.as_str())
    );
    drop(rc);
    drop(rc2);
    println!("after drop weak upgrade {:?}", weak.upgrade().map(|_| ()));
    drop(weak);

    // Alignment up to a page.
    for align in [8usize, 64, 4096] {
        let layout = Layout::from_size_align(24, align).unwrap();
        // SAFETY: `layout` has a non-zero size.
        let p = unsafe { alloc::alloc::alloc(layout) };
        println!(
            "align {align}: {}",
            !p.is_null() && (p as usize).is_multiple_of(align)
        );
        // SAFETY: `p` came from `alloc` with this `layout`.
        unsafe { alloc::alloc::dealloc(p, layout) };
    }

    // Many small allocations of mixed sizes, all freed.
    let mut many: Vec<Box<[u8]>> = Vec::new();
    for i in 0..2000usize {
        many.push(alloc::vec![i as u8; 1 + i % 300].into_boxed_slice());
    }
    let ok = many
        .iter()
        .enumerate()
        .all(|(i, b)| b.len() == 1 + i % 300 && b.iter().all(|&x| x == i as u8));
    println!("2000 mixed blocks intact: {ok}");
    drop(many);
    drop(s);
    drop(b);

    let st = heap::stats();
    println!("all freed: {}", st.in_use == base);
    purebin_machine::klog!(
        "heap: {} bytes in use, {} KiB taken from RAM",
        st.in_use,
        st.reserved >> 10
    );
    core::future::ready(Ok(()))
}
