//! Reads some of /src (a file system the kernel tracks): files, a listing,
//! a stat, a followed link, misses. The harness then checks which edits
//! of /src count as changes (see ../src/main.rs).

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_longlong, c_uint};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

/// musl's `DIR`, opaque.
#[repr(C)]
struct DIR {
    _private: [u8; 0],
}

/// musl's `struct dirent`, only pointed at.
#[repr(C)]
struct dirent {
    _private: [u8; 0],
}

#[repr(C)]
struct timespec {
    tv_sec: i64,
    tv_nsec: c_long,
}

/// `struct stat` for aarch64 (musl's arch/aarch64/bits/stat.h).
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
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn read(fd: c_int, buf: *mut u8, count: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn opendir(path: *const c_char) -> *mut DIR;
    fn readdir(d: *mut DIR) -> *mut dirent;
    fn closedir(d: *mut DIR) -> c_int;
    fn stat(path: *const c_char, st: *mut stat) -> c_int;
    fn access(path: *const c_char, mode: c_int) -> c_int;
}

const O_RDONLY: c_int = 0;
const R_OK: c_int = 4;

unsafe fn cat(path: *const c_char) {
    unsafe {
        let mut buf = [0u8; 128];
        let fd = open(path, O_RDONLY);
        let n = if fd < 0 {
            -1
        } else {
            read(fd, buf.as_mut_ptr(), buf.len() - 1)
        };
        buf[if n < 0 { 0 } else { n as usize }] = 0;
        let text = if n < 0 {
            c"(missing)\n".as_ptr()
        } else {
            buf.as_ptr().cast()
        };
        printf(c"%s: %s".as_ptr(), path, text);
        if fd >= 0 {
            close(fd);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        cat(c"/src/a.js".as_ptr());
        cat(c"/src/lib/c.js".as_ptr());
        cat(c"/src/link".as_ptr());
        cat(c"/src/dash".as_ptr());
        cat(c"/src/tab\tname".as_ptr());
        let d = opendir(c"/src/lib".as_ptr());
        let mut entries: c_int = 0;
        while !readdir(d).is_null() {
            entries += 1;
        }
        closedir(d);
        printf(c"/src/lib: %d entries\n".as_ptr(), entries);
        let mut st = core::mem::MaybeUninit::<stat>::uninit();
        stat(c"/src/meta.txt".as_ptr(), st.as_mut_ptr());
        printf(
            c"/src/meta.txt: %lld bytes\n".as_ptr(),
            (*st.as_ptr()).st_size as c_longlong,
        );
        let found = |r: c_int| {
            if r == 0 {
                c"found".as_ptr()
            } else {
                c"missing".as_ptr()
            }
        };
        printf(
            c"/src/missing.js: %s\n".as_ptr(),
            found(access(c"/src/missing.js".as_ptr(), R_OK)),
        );
        printf(
            c"/src/none/x.js: %s\n".as_ptr(),
            found(stat(c"/src/none/x.js".as_ptr(), st.as_mut_ptr())),
        );
        0
    }
}
