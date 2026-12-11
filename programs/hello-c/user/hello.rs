//! Static test program: stdio, argv/envp, and heap allocation via musl.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_void};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn printf(format: *const c_char, ...) -> c_int;
    fn getenv(name: *const c_char) -> *const c_char;
    fn malloc(size: usize) -> *mut u8;
    fn free(p: *mut u8);
    fn memset(p: *mut c_void, c: c_int, n: usize) -> *mut c_void;
    fn perror(s: *const c_char);
    fn syscall(nr: c_long, ...) -> c_long;
}

#[cfg(target_arch = "aarch64")]
const SYS_BRK: c_long = 214;
#[cfg(target_arch = "x86_64")]
const SYS_BRK: c_long = 12;

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        printf(c"Hello from C (musl)!\n".as_ptr());
        for i in 0..argc {
            printf(c"argv[%d] = %s\n".as_ptr(), i, *argv.add(i as usize));
        }
        let greeting = getenv(c"GREETING".as_ptr());
        let greeting = if greeting.is_null() {
            c"(unset)".as_ptr()
        } else {
            greeting
        };
        printf(c"GREETING = %s\n".as_ptr(), greeting);

        // Small and large allocations exercise both brk and mmap in musl's malloc.
        let sizes = [16usize, 4096, 300000];
        let mut sum: u64 = 0;
        for (i, &size) in sizes.iter().enumerate() {
            let p = malloc(size);
            if p.is_null() {
                perror(c"malloc".as_ptr());
                return 1;
            }
            memset(p.cast(), i as c_int + 1, size);
            for j in 0..size {
                sum += u64::from(*p.add(j));
            }
            free(p);
        }
        printf(c"heap checksum = %lu\n".as_ptr(), sum);

        // musl's malloc only uses mmap, so test the program break directly.
        let start = syscall(SYS_BRK, 0usize) as *mut u8;
        let end = syscall(SYS_BRK, start.add(100000)) as *mut u8;
        if end != start.add(100000) {
            printf(c"brk failed\n".as_ptr());
            return 1;
        }
        memset(start.cast(), b'x' as c_int, 100000);
        printf(
            c"brk grew by %ld bytes, last byte '%c'\n".as_ptr(),
            end.offset_from(start) as c_long,
            c_int::from(*end.sub(1)),
        );
        0
    }
}
