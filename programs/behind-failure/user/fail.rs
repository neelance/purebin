//! The tool "fail": writes /made.txt, then exits 2 (a failed run: its
//! output isn't ready), or with its argument's code (`fail 0`, `fail 3`).

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[repr(C)]
struct FILE {
    _opaque: [u8; 0],
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE;
    fn fputs(s: *const c_char, f: *mut FILE) -> c_int;
    fn fclose(f: *mut FILE) -> c_int;
    fn atoi(s: *const c_char) -> c_int;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        let f = fopen(c"/made.txt".as_ptr(), c"w".as_ptr());
        fputs(c"made\n".as_ptr(), f);
        fclose(f);
        if argc > 1 { atoi(*argv.add(1)) } else { 2 }
    }
}
