//! `step make [stamp|fail|all]` reads /src/make.txt and writes /out/big.bin
//! (1.5 MiB) and /out/stamp.txt: the first two bytes it read, with `stamp`
//! or `all` the time after them. big.bin is another for each argument, and
//! with `all` depends on the time too. With an argument it exits with 3 if
//! it can't have the time.
//!
//! `step read` reads /in/out/big.bin and /src/read.txt and writes
//! /read.txt: how many bytes, whether each is as `make` writes it (one
//! more than the last, modulo 251), and what /src/read.txt says.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_uint};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[repr(C)]
struct timespec {
    tv_sec: i64,
    tv_nsec: c_long,
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn snprintf(s: *mut c_char, n: usize, format: *const c_char, ...) -> c_int;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn read(fd: c_int, buf: *mut u8, count: usize) -> isize;
    fn write(fd: c_int, buf: *const u8, count: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn mkdir(path: *const c_char, mode: c_uint) -> c_int;
    fn clock_gettime(clock: c_int, t: *mut timespec) -> c_int;
}

const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 0o1;
const O_CREAT: c_int = 0o100;
const O_TRUNC: c_int = 0o1000;

const BIG: usize = 1536 << 10;
static mut BUF: [u8; BIG + 1] = [0; BIG + 1];

unsafe fn put(path: *const c_char, bytes: *const u8, n: usize) {
    unsafe {
        let fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0o644 as c_uint);
        if fd < 0 || write(fd, bytes, n) != n as isize {
            abort();
        }
        close(fd);
    }
}

/// Reads up to `max` bytes of `path`.
unsafe fn get(path: *const c_char, buf: *mut u8, max: usize) -> usize {
    unsafe {
        let fd = open(path, O_RDONLY);
        if fd < 0 {
            abort();
        }
        let mut n = 0;
        loop {
            match read(fd, buf.add(n), max - n) {
                0 => break,
                r if r > 0 => n += r as usize,
                _ => abort(),
            }
        }
        close(fd);
        n
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        if argc < 2 {
            return 2;
        }
        let big = (&raw mut BUF).cast::<u8>();
        let mut text = [0u8; 64];
        let mut line = [0u8; 128];
        if **argv.add(1) as u8 == b'm' {
            get(c"/src/make.txt".as_ptr(), text.as_mut_ptr(), text.len() - 1);
            let mut now = 0;
            if argc > 2 {
                let mut t = timespec { tv_sec: 0, tv_nsec: 0 };
                if clock_gettime(0, &mut t) != 0 {
                    return 3;
                }
                now = t.tv_sec * 1_000_000_000 + t.tv_nsec as i64;
            }
            let first = match if argc > 2 { **argv.add(2) as u8 } else { 0 } {
                0 => 0,
                b's' => 1,
                b'f' => 2,
                // Another at each execution: the time in units of 1.024 us.
                _ => 3 + ((now >> 10) % 240) as usize,
            };
            for i in 0..BIG {
                *big.add(i) = ((i + first) % 251) as u8;
            }
            if mkdir(c"/out".as_ptr(), 0o755) < 0 {
                return 1;
            }
            put(c"/out/big.bin".as_ptr(), big, BIG);
            if first == 2 {
                now = 0; // `fail`: only whether it could be had matters
            }
            let n = snprintf(
                line.as_mut_ptr().cast(),
                line.len(),
                c"%.2s%lld\n".as_ptr(),
                text.as_ptr(),
                now,
            );
            put(c"/out/stamp.txt".as_ptr(), line.as_ptr(), n as usize);
            return 0;
        }
        let n = get(c"/in/out/big.bin".as_ptr(), big, BIG + 1);
        let mut ok = true;
        for i in 1..n {
            ok &= *big.add(i) as usize == (*big.add(i - 1) as usize + 1) % 251;
        }
        let max = text.len() - 1;
        get(c"/src/read.txt".as_ptr(), text.as_mut_ptr(), max);
        let n = snprintf(
            line.as_mut_ptr().cast(),
            line.len(),
            c"%lu bytes, %s; %s".as_ptr(),
            n,
            if ok { c"as written".as_ptr() } else { c"wrong".as_ptr() },
            text.as_ptr(),
        );
        put(c"/read.txt".as_ptr(), line.as_ptr(), n as usize);
        0
    }
}
