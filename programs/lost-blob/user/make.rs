//! Reads /src/make.txt (its input), then writes /out/big.bin (1.5 MiB:
//! byte i is i % 251) and /out/small.txt: the same whatever it read, or
//! with an argument the first line of what it read.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_uint};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn printf(format: *const c_char, ...) -> c_int;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn read(fd: c_int, buf: *mut u8, count: usize) -> isize;
    fn write(fd: c_int, buf: *const u8, count: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn mkdir(path: *const c_char, mode: c_uint) -> c_int;
}

const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 0o1;
const O_CREAT: c_int = 0o100;
const O_TRUNC: c_int = 0o1000;

const BIG: usize = 1536 << 10;
static mut BIG_BUF: [u8; BIG] = [0; BIG];

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int) -> c_int {
    unsafe {
        let big = (&raw mut BIG_BUF).cast::<u8>();
        let mut seed = [0u8; 64];
        let mut fd = open(c"/src/make.txt".as_ptr(), O_RDONLY);
        let n = if fd < 0 { -1 } else { read(fd, seed.as_mut_ptr(), seed.len()) };
        if n < 0 {
            printf(c"make: can't read /src/make.txt\n".as_ptr());
            return 1;
        }
        close(fd);
        for i in 0..BIG {
            *big.add(i) = (i % 251) as u8;
        }
        if mkdir(c"/out".as_ptr(), 0o755) < 0 {
            printf(c"make: can't make /out\n".as_ptr());
            return 1;
        }
        fd = open(
            c"/out/big.bin".as_ptr(),
            O_WRONLY | O_CREAT | O_TRUNC,
            0o644 as c_uint,
        );
        if fd < 0 || write(fd, big, BIG) != BIG as isize {
            printf(c"make: can't write /out/big.bin\n".as_ptr());
            return 1;
        }
        close(fd);
        fd = open(
            c"/out/small.txt".as_ptr(),
            O_WRONLY | O_CREAT | O_TRUNC,
            0o644 as c_uint,
        );
        let line = seed[..n as usize].split_inclusive(|&b| b == b'\n').next();
        let small = if argc > 1 { line.unwrap_or(b"") } else { b"small\n" };
        if fd < 0 || write(fd, small.as_ptr(), small.len()) != small.len() as isize {
            printf(c"make: can't write /out/small.txt\n".as_ptr());
            return 1;
        }
        close(fd);
        0
    }
}
