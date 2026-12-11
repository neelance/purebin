//! Exercises writable files: create, append, O_EXCL, holes, truncate, large
//! writes, rename, unlink-while-open, stdio, editing an existing file.
//! argv[1] is the base directory ("/" in the kernel; a temp dir on a host),
//! and <base>/data/in.txt must exist with the line "original contents".

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_uint};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[repr(C)]
struct FILE {
    _private: [u8; 0],
}

#[repr(C)]
struct timespec {
    tv_sec: i64,
    tv_nsec: c_long,
}

/// `struct stat` of aarch64 musl (arch/aarch64/bits/stat.h).
#[cfg(target_arch = "aarch64")]
#[repr(C)]
struct stat {
    st_dev: u64,
    st_ino: u64,
    st_mode: c_uint,
    st_nlink: c_uint,
    st_uid: c_uint,
    st_gid: c_uint,
    st_rdev: u64,
    __pad: u64,
    st_size: i64,
    st_blksize: c_int,
    __pad2: c_int,
    st_blocks: i64,
    st_atim: timespec,
    st_mtim: timespec,
    st_ctim: timespec,
    __unused: [c_uint; 2],
}

/// musl's `struct stat` for x86_64 (arch/x86_64/bits/stat.h).
#[cfg(target_arch = "x86_64")]
#[repr(C)]
struct stat {
    st_dev: u64,
    st_ino: u64,
    st_nlink: u64,
    st_mode: c_uint,
    st_uid: c_uint,
    st_gid: c_uint,
    __pad0: c_uint,
    st_rdev: u64,
    st_size: i64,
    st_blksize: i64,
    st_blocks: i64,
    st_atim: timespec,
    st_mtim: timespec,
    st_ctim: timespec,
    __unused: [i64; 3],
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn printf(format: *const c_char, ...) -> c_int;
    fn snprintf(s: *mut c_char, n: usize, format: *const c_char, ...) -> c_int;
    fn fprintf(f: *mut FILE, format: *const c_char, ...) -> c_int;
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE;
    fn fputs(s: *const c_char, f: *mut FILE) -> c_int;
    fn fclose(f: *mut FILE) -> c_int;
    fn strerror(e: c_int) -> *const c_char;
    fn __errno_location() -> *mut c_int;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn read(fd: c_int, buf: *mut u8, n: usize) -> isize;
    fn write(fd: c_int, buf: *const u8, n: usize) -> isize;
    fn pread(fd: c_int, buf: *mut u8, n: usize, off: i64) -> isize;
    fn pwrite(fd: c_int, buf: *const u8, n: usize, off: i64) -> isize;
    fn lseek(fd: c_int, off: i64, whence: c_int) -> i64;
    fn ftruncate(fd: c_int, len: i64) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn rename(old: *const c_char, new: *const c_char) -> c_int;
    fn unlink(path: *const c_char) -> c_int;
    fn stat(path: *const c_char, st: *mut stat) -> c_int;
}

const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 0o1;
const O_RDWR: c_int = 0o2;
const O_CREAT: c_int = 0o100;
const O_EXCL: c_int = 0o200;
const O_TRUNC: c_int = 0o1000;
const O_APPEND: c_int = 0o2000;
const SEEK_SET: c_int = 0;
const SEEK_END: c_int = 2;

fn errno() -> c_int {
    unsafe { *__errno_location() }
}

static mut BASE: *const c_char = core::ptr::null();

unsafe fn at(rel: *const c_char) -> *const c_char {
    static mut BUFS: [[c_char; 512]; 4] = [[0; 512]; 4];
    static mut I: c_int = 0;
    unsafe {
        let b = (&raw mut BUFS[(I as c_uint % 4) as usize]).cast::<c_char>();
        I += 1;
        snprintf(b, 512, c"%s/%s".as_ptr(), BASE, rel);
        b
    }
}

unsafe fn show(rel: *const c_char) {
    let mut buf = [0u8; 256];
    unsafe {
        let fd = open(at(rel), O_RDONLY);
        if fd < 0 {
            printf(c"  %s: %s\n".as_ptr(), rel, strerror(errno()));
            return;
        }
        let n = read(fd, buf.as_mut_ptr(), buf.len() - 1);
        close(fd);
        buf[if n < 0 { 0 } else { n as usize }] = 0;
        let mut p = buf.as_mut_ptr();
        while *p != 0 {
            if *p == b'\n' {
                *p = b'|';
            }
            p = p.add(1);
        }
        printf(
            c"  %s = \"%s\" (%zd bytes)\n".as_ptr(),
            rel,
            buf.as_ptr(),
            n,
        );
    }
}

unsafe fn size_of(rel: *const c_char) -> c_long {
    let mut st = core::mem::MaybeUninit::<stat>::uninit();
    unsafe {
        if stat(at(rel), st.as_mut_ptr()) == 0 {
            st.assume_init_ref().st_size as c_long
        } else {
            -c_long::from(errno())
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        BASE = if argc > 1 {
            *argv.add(1)
        } else {
            c"/".as_ptr()
        };

        printf(c"1. create and write\n".as_ptr());
        let mut fd = open(
            at(c"tmp_a.txt".as_ptr()),
            O_CREAT | O_WRONLY | O_TRUNC,
            0o644,
        );
        write(fd, c"hello\n".as_ptr().cast(), 6);
        close(fd);
        show(c"tmp_a.txt".as_ptr());

        printf(c"2. append\n".as_ptr());
        fd = open(at(c"tmp_a.txt".as_ptr()), O_WRONLY | O_APPEND);
        write(fd, c"world\n".as_ptr().cast(), 6);
        close(fd);
        show(c"tmp_a.txt".as_ptr());

        printf(c"3. O_EXCL on an existing file\n".as_ptr());
        fd = open(
            at(c"tmp_a.txt".as_ptr()),
            O_CREAT | O_EXCL | O_WRONLY,
            0o644,
        );
        printf(
            c"  open: %s\n".as_ptr(),
            if fd < 0 {
                strerror(errno())
            } else {
                c"succeeded".as_ptr()
            },
        );

        printf(c"4. pwrite past the end leaves zeros\n".as_ptr());
        fd = open(at(c"tmp_a.txt".as_ptr()), O_RDWR);
        pwrite(fd, c"X".as_ptr().cast(), 1, 20);
        let mut buf = [0u8; 32];
        let mut n = pread(fd, buf.as_mut_ptr(), buf.len(), 0);
        let mut zeros: c_int = 0;
        for i in 0..n {
            zeros += c_int::from(buf[i as usize] == 0);
        }
        printf(
            c"  size %ld, read %zd, zeros %d, last '%c'\n".as_ptr(),
            size_of(c"tmp_a.txt".as_ptr()),
            n,
            zeros,
            c_int::from(buf[n as usize - 1]),
        );

        printf(c"5. ftruncate shrinks\n".as_ptr());
        ftruncate(fd, 5);
        close(fd);
        show(c"tmp_a.txt".as_ptr());

        printf(c"6. 1 MiB file in 4 KiB writes\n".as_ptr());
        fd = open(
            at(c"tmp_big.bin".as_ptr()),
            O_CREAT | O_RDWR | O_TRUNC,
            0o644,
        );
        let mut chunk = [0u8; 4096];
        for i in 0..256 {
            for j in 0..4096 {
                chunk[j] = (i * 31 + j) as u8;
            }
            write(fd, chunk.as_ptr(), chunk.len());
        }
        let mut sum: u64 = 0;
        lseek(fd, 0, SEEK_SET);
        loop {
            n = read(fd, chunk.as_mut_ptr(), chunk.len());
            if n <= 0 {
                break;
            }
            for j in 0..n {
                sum = sum
                    .wrapping_mul(31)
                    .wrapping_add(u64::from(chunk[j as usize]));
            }
        }
        printf(
            c"  size %ld, end %ld, checksum %lu\n".as_ptr(),
            size_of(c"tmp_big.bin".as_ptr()),
            lseek(fd, 0, SEEK_END) as c_long,
            sum,
        );
        close(fd);

        printf(c"7. rename\n".as_ptr());
        rename(at(c"tmp_a.txt".as_ptr()), at(c"tmp_b.txt".as_ptr()));
        show(c"tmp_a.txt".as_ptr());
        show(c"tmp_b.txt".as_ptr());

        printf(c"8. unlink while open\n".as_ptr());
        fd = open(at(c"tmp_b.txt".as_ptr()), O_RDONLY);
        unlink(at(c"tmp_b.txt".as_ptr()));
        n = read(fd, buf.as_mut_ptr(), buf.len());
        printf(c"  read after unlink: %zd bytes\n".as_ptr(), n);
        close(fd);
        show(c"tmp_b.txt".as_ptr());

        printf(c"9. stdio\n".as_ptr());
        let mut f = fopen(at(c"tmp_log.txt".as_ptr()), c"w".as_ptr());
        for i in 1..=3 {
            fprintf(f, c"line %d of %d\n".as_ptr(), i as c_int, 3 as c_int);
        }
        fclose(f);
        f = fopen(at(c"tmp_log.txt".as_ptr()), c"a".as_ptr());
        fputs(c"appended\n".as_ptr(), f);
        fclose(f);
        show(c"tmp_log.txt".as_ptr());

        printf(c"10. edit an existing file in place\n".as_ptr());
        fd = open(at(c"data/in.txt".as_ptr()), O_RDWR);
        write(fd, c"ORIGINAL".as_ptr().cast(), 8);
        close(fd);
        show(c"data/in.txt".as_ptr());

        printf(c"11. cleanup\n".as_ptr());
        unlink(at(c"tmp_big.bin".as_ptr()));
        unlink(at(c"tmp_log.txt".as_ptr()));
        printf(
            c"  tmp_big.bin: %ld, tmp_log.txt: %ld\n".as_ptr(),
            size_of(c"tmp_big.bin".as_ptr()),
            size_of(c"tmp_log.txt".as_ptr()),
        );

        printf(c"12. leave a report file\n".as_ptr());
        f = fopen(at(c"report.txt".as_ptr()), c"w".as_ptr());
        fprintf(f, c"files test report\n".as_ptr());
        for i in 1..=5 {
            fprintf(
                f,
                c"%d squared is %d\n".as_ptr(),
                i as c_int,
                (i * i) as c_int,
            );
        }
        fclose(f);
        printf(
            c"  report.txt: %ld bytes\n".as_ptr(),
            size_of(c"report.txt".as_ptr()),
        );
        0
    }
}
