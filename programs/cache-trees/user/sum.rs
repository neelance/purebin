//! Reads every file under /in but /in/bin (directories in name order) and prints how
//! many there are, their bytes and an FNV-1a hash over their paths and
//! contents.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_ulonglong, c_void};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

/// musl's `DIR`, opaque.
#[repr(C)]
struct DIR {
    _private: [u8; 0],
}

/// musl's `struct dirent`.
#[repr(C)]
struct dirent {
    d_ino: u64,
    d_off: i64,
    d_reclen: u16,
    d_type: u8,
    d_name: [c_char; 256],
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
    fn snprintf(s: *mut c_char, n: usize, format: *const c_char, ...) -> c_int;
    fn strcmp(a: *const c_char, b: *const c_char) -> c_int;
    fn strlen(s: *const c_char) -> usize;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn opendir(name: *const c_char) -> *mut DIR;
    fn readdir(d: *mut DIR) -> *mut dirent;
    fn closedir(d: *mut DIR) -> c_int;
    fn lstat(path: *const c_char, st: *mut stat) -> c_int;
}

const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 1;
const O_CREAT: c_int = 0o100;
const O_TRUNC: c_int = 0o1000;

const S_IFMT: c_uint = 0o170000;
const S_IFDIR: c_uint = 0o040000;
const S_IFREG: c_uint = 0o100000;

static mut FILES: c_ulong = 0;
static mut BYTES: c_ulong = 0;
static mut FNV: c_ulonglong = 1469598103934665603;

unsafe fn mix(p: *const u8, n: usize) {
    for i in 0..n {
        unsafe { FNV = (FNV ^ c_ulonglong::from(*p.add(i))).wrapping_mul(1099511628211) };
    }
}

const BUF_SIZE: usize = 65536;
static mut BUF: [u8; BUF_SIZE] = [0; BUF_SIZE];

unsafe fn walk(dir: *const c_char) -> c_int {
    unsafe {
        let d = opendir(dir);
        if d.is_null() {
            printf(c"sum: can't open %s\n".as_ptr(), dir);
            return 1;
        }
        loop {
            let e = readdir(d);
            if e.is_null() {
                break;
            }
            let name = (*e).d_name.as_ptr();
            if strcmp(name, c".".as_ptr()) == 0 || strcmp(name, c"..".as_ptr()) == 0 {
                continue;
            }
            let mut path = [0 as c_char; 512];
            snprintf(path.as_mut_ptr(), path.len(), c"%s/%s".as_ptr(), dir, name);
            let path = path.as_ptr();
            if strcmp(path, c"/in/bin".as_ptr()) == 0 {
                continue; // itself: its bytes are the compiler's
            }
            let mut st: stat = core::mem::zeroed();
            if lstat(path, &mut st) < 0 {
                printf(c"sum: can't stat %s\n".as_ptr(), path);
                return 1;
            }
            if st.st_mode & S_IFMT == S_IFDIR {
                if walk(path) != 0 {
                    return 1;
                }
            } else if st.st_mode & S_IFMT == S_IFREG {
                let fd = open(path, O_RDONLY);
                if fd < 0 {
                    printf(c"sum: can't open %s\n".as_ptr(), path);
                    return 1;
                }
                mix(path.cast(), strlen(path));
                let buf = (&raw mut BUF).cast::<u8>();
                loop {
                    let n = read(fd, buf.cast(), BUF_SIZE);
                    if n <= 0 {
                        break;
                    }
                    mix(buf, n as usize);
                    BYTES += n as c_ulong;
                }
                close(fd);
                FILES += 1;
            }
        }
        closedir(d);
        0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        if argc > 1 {
            // writes `argv[1]` instead
            let fd = open(*argv.add(1), O_WRONLY | O_CREAT | O_TRUNC, 0o644 as c_uint);
            if fd < 0 || write(fd, c"written\n".as_ptr().cast(), 8) != 8 {
                printf(c"sum: can't write %s\n".as_ptr(), *argv.add(1));
                return 1;
            }
            close(fd);
            return 0;
        }
        if walk(c"/in".as_ptr()) != 0 {
            return 1;
        }
        printf(
            c"sum: %lu files, %lu bytes, fnv %016llx\n".as_ptr(),
            FILES,
            BYTES,
            FNV,
        );
        0
    }
}
