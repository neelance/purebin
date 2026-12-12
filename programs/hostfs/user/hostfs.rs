//! Reads a host directory mounted read-only at /app (programs/hostfs/share):
//! files, listings, symbolic links, a deep path, a big file, and the
//! errors of a read-only mount. Prints what happened, so the output can be
//! compared with Linux (a read-only bind mount of the same directory).

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_uint, c_void};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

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
    fn sprintf(s: *mut c_char, format: *const c_char, ...) -> c_int;
    fn strerror(e: c_int) -> *const c_char;
    fn strcmp(a: *const c_char, b: *const c_char) -> c_int;
    fn strlen(s: *const c_char) -> usize;
    fn malloc(size: usize) -> *mut c_char;
    fn qsort(
        base: *mut c_void,
        n: usize,
        size: usize,
        cmp: unsafe extern "C" fn(*const c_void, *const c_void) -> c_int,
    );
    fn __errno_location() -> *mut c_int;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn read(fd: c_int, buf: *mut c_char, n: usize) -> isize;
    fn lseek(fd: c_int, off: i64, whence: c_int) -> i64;
    fn close(fd: c_int) -> c_int;
    fn opendir(path: *const c_char) -> *mut DIR;
    fn readdir(d: *mut DIR) -> *mut dirent;
    fn closedir(d: *mut DIR) -> c_int;
    fn stat(path: *const c_char, st: *mut stat) -> c_int;
    fn lstat(path: *const c_char, st: *mut stat) -> c_int;
    fn readlink(path: *const c_char, buf: *mut c_char, n: usize) -> isize;
    fn mkdir(path: *const c_char, mode: c_uint) -> c_int;
    fn unlink(path: *const c_char) -> c_int;
    fn access(path: *const c_char, mode: c_int) -> c_int;
    fn rename(from: *const c_char, to: *const c_char) -> c_int;
    fn truncate(path: *const c_char, len: i64) -> c_int;
}

const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 0o1;
const O_CREAT: c_int = 0o100;
const SEEK_SET: c_int = 0;
const W_OK: c_int = 2;
const R_OK: c_int = 4;
const DT_DIR: u8 = 4;
const DT_REG: u8 = 8;
const DT_LNK: u8 = 10;
const S_IFMT: c_uint = 0o170000;
const S_IFDIR: c_uint = 0o040000;
const S_IFREG: c_uint = 0o100000;
const S_IFLNK: c_uint = 0o120000;

fn errno() -> c_int {
    unsafe { *__errno_location() }
}

unsafe fn cat(path: *const c_char) {
    let mut buf = [0 as c_char; 256];
    unsafe {
        let fd = open(path, O_RDONLY);
        if fd < 0 {
            printf(c"open %s: %s\n".as_ptr(), path, strerror(errno()));
            return;
        }
        let n = read(fd, buf.as_mut_ptr(), buf.len() - 1);
        buf[if n < 0 { 0 } else { n as usize }] = 0;
        printf(c"%s: %s".as_ptr(), path, buf.as_ptr());
        close(fd);
    }
}

unsafe extern "C" fn cmp(a: *const c_void, b: *const c_void) -> c_int {
    unsafe { strcmp(*a.cast::<*const c_char>(), *b.cast::<*const c_char>()) }
}

unsafe fn list(path: *const c_char) {
    unsafe {
        let d = opendir(path);
        if d.is_null() {
            printf(c"opendir %s: %s\n".as_ptr(), path, strerror(errno()));
            return;
        }
        let mut names = [core::ptr::null_mut::<c_char>(); 64];
        let mut n: c_int = 0;
        loop {
            let e = readdir(d);
            if e.is_null() || n >= 64 {
                break;
            }
            let t = (*e).d_type;
            let r#type = if t == DT_DIR {
                b'd'
            } else if t == DT_LNK {
                b'l'
            } else if t == DT_REG {
                b'f'
            } else {
                b'?'
            };
            let name = &mut names[n as usize];
            *name = malloc(strlen((*e).d_name.as_ptr()) + 3);
            n += 1;
            sprintf(
                *name,
                c"%c %s".as_ptr(),
                c_int::from(r#type),
                (*e).d_name.as_ptr(),
            );
        }
        closedir(d);
        // Sort by name (after the type letter): orders differ between file systems.
        qsort(
            names.as_mut_ptr().cast(),
            n as usize,
            size_of::<*mut c_char>(),
            cmp,
        );
        printf(c"listing of %s:".as_ptr(), path);
        for i in 0..n {
            printf(c" [%s]".as_ptr(), names[i as usize]);
        }
        printf(c"\n".as_ptr());
    }
}

unsafe fn stat_of(path: *const c_char, follow: bool) {
    let mut st = core::mem::MaybeUninit::<stat>::uninit();
    unsafe {
        let r = if follow {
            stat(path, st.as_mut_ptr())
        } else {
            lstat(path, st.as_mut_ptr())
        };
        let what = if follow { c"stat" } else { c"lstat" }.as_ptr();
        if r < 0 {
            printf(c"%s %s: %s\n".as_ptr(), what, path, strerror(errno()));
            return;
        }
        let st = st.assume_init_ref();
        let fmt = st.st_mode & S_IFMT;
        let kind = if fmt == S_IFREG {
            c"file"
        } else if fmt == S_IFDIR {
            c"dir"
        } else if fmt == S_IFLNK {
            c"link"
        } else {
            c"other"
        }
        .as_ptr();
        if fmt == S_IFDIR {
            printf(
                c"%s %s: %s mode %o\n".as_ptr(),
                what,
                path,
                kind,
                st.st_mode & 0o7777,
            );
        } else {
            printf(
                c"%s %s: %s mode %o size %lld\n".as_ptr(),
                what,
                path,
                kind,
                st.st_mode & 0o7777,
                st.st_size,
            );
        }
    }
}

unsafe fn try_errno(what: *const c_char, r: c_int) {
    unsafe {
        printf(
            c"%s: %s\n".as_ptr(),
            what,
            if r < 0 {
                strerror(errno())
            } else {
                c"ok".as_ptr()
            },
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        cat(c"/app/hello.txt".as_ptr());
        stat_of(c"/app/hello.txt".as_ptr(), true);
        stat_of(c"/app/run.sh".as_ptr(), true);
        stat_of(c"/app/sub".as_ptr(), true);
        list(c"/app".as_ptr());
        list(c"/app/sub/dir".as_ptr());

        // Symbolic links: read, followed, through a directory, dangling.
        let mut target = [0 as c_char; 64];
        let n = readlink(c"/app/link".as_ptr(), target.as_mut_ptr(), target.len() - 1);
        *target.as_mut_ptr().offset(if n < 0 { 0 } else { n }) = 0;
        printf(
            c"readlink /app/link: %s\n".as_ptr(),
            if n < 0 {
                strerror(errno())
            } else {
                target.as_ptr()
            },
        );
        stat_of(c"/app/link".as_ptr(), false);
        stat_of(c"/app/link".as_ptr(), true);
        cat(c"/app/link".as_ptr());
        cat(c"/app/sublink/deep.txt".as_ptr());
        stat_of(c"/app/dangling".as_ptr(), false);
        stat_of(c"/app/dangling".as_ptr(), true);

        // More than 16 names: several walks.
        cat(c"/app/deep/a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q/leaf.txt".as_ptr());

        // A file bigger than one 9P message, read in small pieces.
        let mut fd = open(c"/app/big.txt".as_ptr(), O_RDONLY);
        let mut sum: u64 = 0;
        let mut len: u64 = 0;
        let mut buf = [0 as c_char; 1000];
        loop {
            let r = read(fd, buf.as_mut_ptr(), buf.len());
            if r <= 0 {
                break;
            }
            for i in 0..r {
                sum = sum
                    .wrapping_mul(31)
                    .wrapping_add(u64::from(*buf.as_ptr().offset(i) as u8));
            }
            len += r as u64;
        }
        close(fd);
        printf(
            c"big.txt: %lu bytes, hash %lx\n".as_ptr(),
            len,
            sum & 0xffffffff,
        );
        fd = open(c"/app/big.txt".as_ptr(), O_RDONLY);
        lseek(fd, 92950, SEEK_SET);
        let r = read(fd, buf.as_mut_ptr(), 100);
        *buf.as_mut_ptr().offset(if r < 0 { 0 } else { r }) = 0;
        printf(c"big.txt from 92950: %s".as_ptr(), buf.as_ptr());
        close(fd);

        // Errors.
        try_errno(
            c"open missing".as_ptr(),
            open(c"/app/missing".as_ptr(), O_RDONLY),
        );
        try_errno(
            c"open through a file".as_ptr(),
            open(c"/app/hello.txt/x".as_ptr(), O_RDONLY),
        );
        try_errno(
            c"open for writing".as_ptr(),
            open(c"/app/hello.txt".as_ptr(), O_WRONLY),
        );
        try_errno(
            c"create".as_ptr(),
            open(c"/app/new.txt".as_ptr(), O_WRONLY | O_CREAT, 0o644),
        );
        try_errno(c"mkdir".as_ptr(), mkdir(c"/app/newdir".as_ptr(), 0o755));
        try_errno(c"unlink".as_ptr(), unlink(c"/app/hello.txt".as_ptr()));
        try_errno(
            c"access W_OK".as_ptr(),
            access(c"/app/hello.txt".as_ptr(), W_OK),
        );
        try_errno(
            c"access R_OK".as_ptr(),
            access(c"/app/hello.txt".as_ptr(), R_OK),
        );

        // The same directory mounted writable at /work: renaming and
        // truncating files nobody opened yet (their bytes aren't here).
        try_errno(
            c"rename".as_ptr(),
            rename(c"/work/run.sh".as_ptr(), c"/work/moved.sh".as_ptr()),
        );
        cat(c"/work/moved.sh".as_ptr());
        try_errno(
            c"truncate".as_ptr(),
            truncate(c"/work/sub/note.txt".as_ptr(), 7),
        );
        cat(c"/work/sub/note.txt".as_ptr());
        printf(c"\n".as_ptr());
        0
    }
}
