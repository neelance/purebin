//! mounts: path behavior across a mount point. The kernel mounts a second
//! file system at /mnt and a read-only one at /ro; on Linux, a tmpfs is
//! mounted at ./mnt, and another, filled first, is remounted read-only at ./ro. Each line
//! prints what happened, so expected.txt comes from Linux. See ../NOTES.md.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_uint, c_void};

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
    fn __errno_location() -> *mut c_int;
    fn printf(format: *const c_char, ...) -> c_int;
    fn strcmp(a: *const c_char, b: *const c_char) -> c_int;
    fn strlen(s: *const c_char) -> usize;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
    fn pread(fd: c_int, buf: *mut c_void, n: usize, offset: i64) -> isize;
    fn lseek(fd: c_int, offset: i64, whence: c_int) -> i64;
    fn close(fd: c_int) -> c_int;
    fn opendir(name: *const c_char) -> *mut DIR;
    fn readdir(d: *mut DIR) -> *mut dirent;
    fn closedir(d: *mut DIR) -> c_int;
    fn stat(path: *const c_char, st: *mut stat) -> c_int;
    fn rename(from: *const c_char, to: *const c_char) -> c_int;
    fn rmdir(path: *const c_char) -> c_int;
    fn mkdir(path: *const c_char, mode: c_uint) -> c_int;
    fn unlink(path: *const c_char) -> c_int;
    fn symlink(target: *const c_char, path: *const c_char) -> c_int;
    fn truncate(path: *const c_char, length: i64) -> c_int;
    fn access(path: *const c_char, mode: c_int) -> c_int;
}

const ENOENT: c_int = 2;
const EBUSY: c_int = 16;
const EEXIST: c_int = 17;
const EXDEV: c_int = 18;
const ENOTDIR: c_int = 20;
const EISDIR: c_int = 21;
const EROFS: c_int = 30;

const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 1;
const O_RDWR: c_int = 2;
const O_CREAT: c_int = 0o100;
const O_TRUNC: c_int = 0o1000;

const SEEK_END: c_int = 2;
const W_OK: c_int = 2;
const R_OK: c_int = 4;

const S_IFMT: c_uint = 0o170000;
const S_IFDIR: c_uint = 0o040000;

fn res(r: c_int) -> *const c_char {
    if r >= 0 {
        return c"ok".as_ptr();
    }
    match unsafe { *__errno_location() } {
        ENOENT => c"ENOENT".as_ptr(),
        EXDEV => c"EXDEV".as_ptr(),
        EBUSY => c"EBUSY".as_ptr(),
        ENOTDIR => c"ENOTDIR".as_ptr(),
        EISDIR => c"EISDIR".as_ptr(),
        EEXIST => c"EEXIST".as_ptr(),
        EROFS => c"EROFS".as_ptr(),
        _ => c"other".as_ptr(),
    }
}

unsafe fn put(path: *const c_char, text: *const c_char) {
    unsafe {
        let fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0o644 as c_uint);
        write(fd, text.cast(), strlen(text));
        close(fd);
    }
}

unsafe fn get(path: *const c_char, buf: *mut c_char, n: usize) {
    unsafe {
        let fd = open(path, O_RDONLY);
        let got = if fd < 0 {
            -1
        } else {
            read(fd, buf.cast(), n - 1)
        };
        *buf.add(if got < 0 { 0 } else { got as usize }) = 0;
        if fd >= 0 {
            close(fd);
        }
    }
}

unsafe fn listed(dir: *const c_char, name: *const c_char) -> bool {
    unsafe {
        let d = opendir(dir);
        if d.is_null() {
            return false;
        }
        let mut found = false;
        loop {
            let e = readdir(d);
            if e.is_null() {
                break;
            }
            found |= strcmp((*e).d_name.as_ptr(), name) == 0;
        }
        closedir(d);
        found
    }
}

fn yes(b: bool) -> *const c_char {
    if b { c"yes".as_ptr() } else { c"no".as_ptr() }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let mut buf = [0 as c_char; 64];
        let buf = buf.as_mut_ptr();
        let n = 64;
        let mut top: stat = core::mem::zeroed();
        let mut mnt: stat = core::mem::zeroed();
        put(c"top.txt".as_ptr(), c"on the root".as_ptr());
        put(c"mnt/a.txt".as_ptr(), c"on the mount".as_ptr());
        get(c"mnt/a.txt".as_ptr(), buf, n);
        printf(c"file on the mount: \"%s\"\n".as_ptr(), buf);
        get(c"mnt/../top.txt".as_ptr(), buf, n);
        printf(c"mnt/../top.txt: \"%s\"\n".as_ptr(), buf);
        stat(c".".as_ptr(), &mut top);
        stat(c"mnt".as_ptr(), &mut mnt);
        printf(
            c"mount point is a directory: %s\n".as_ptr(),
            yes(mnt.st_mode & S_IFMT == S_IFDIR),
        );
        printf(
            c"different st_dev: %s\n".as_ptr(),
            yes(top.st_dev != mnt.st_dev),
        );
        printf(
            c"root lists mnt: %s\n".as_ptr(),
            yes(listed(c".".as_ptr(), c"mnt".as_ptr())),
        );
        printf(
            c"deep lists store: %s\n".as_ptr(),
            yes(listed(c"deep".as_ptr(), c"store".as_ptr())),
        );
        printf(
            c"mnt lists a.txt: %s, top.txt: %s\n".as_ptr(),
            yes(listed(c"mnt".as_ptr(), c"a.txt".as_ptr())),
            yes(listed(c"mnt".as_ptr(), c"top.txt".as_ptr())),
        );
        printf(
            c"rename root -> mount: %s\n".as_ptr(),
            res(rename(c"top.txt".as_ptr(), c"mnt/top.txt".as_ptr())),
        );
        printf(
            c"rename mount -> root: %s\n".as_ptr(),
            res(rename(c"mnt/a.txt".as_ptr(), c"a.txt".as_ptr())),
        );
        printf(
            c"rename within the mount: %s\n".as_ptr(),
            res(rename(c"mnt/a.txt".as_ptr(), c"mnt/b.txt".as_ptr())),
        );
        printf(
            c"mnt lists b.txt: %s, a.txt: %s\n".as_ptr(),
            yes(listed(c"mnt".as_ptr(), c"b.txt".as_ptr())),
            yes(listed(c"mnt".as_ptr(), c"a.txt".as_ptr())),
        );
        printf(
            c"rmdir the mount point: %s\n".as_ptr(),
            res(rmdir(c"mnt".as_ptr())),
        );
        printf(
            c"mkdir on the mount: %s, again: %s\n".as_ptr(),
            res(mkdir(c"mnt/sub".as_ptr(), 0o755)),
            res(mkdir(c"mnt/sub".as_ptr(), 0o755)),
        );
        printf(
            c"create mnt/sub/: %s\n".as_ptr(),
            res(open(
                c"mnt/sub/".as_ptr(),
                O_WRONLY | O_CREAT,
                0o644 as c_uint,
            )),
        );
        printf(
            c"open mnt/b.txt/: %s\n".as_ptr(),
            res(open(c"mnt/b.txt/".as_ptr(), O_RDONLY)),
        );
        printf(
            c"unlink on the mount: %s, then stat: %s\n".as_ptr(),
            res(unlink(c"mnt/b.txt".as_ptr())),
            res(stat(c"mnt/b.txt".as_ptr(), &mut mnt)),
        );
        rmdir(c"mnt/sub".as_ptr());

        // Symbolic links across the mount point, in both directions.
        put(c"mnt/m.txt".as_ptr(), c"via a link".as_ptr());
        symlink(c"mnt/m.txt".as_ptr(), c"tomnt".as_ptr());
        symlink(c"../top.txt".as_ptr(), c"mnt/totop".as_ptr());
        get(c"tomnt".as_ptr(), buf, n);
        printf(c"link on the root into the mount: \"%s\"\n".as_ptr(), buf);
        get(c"mnt/totop".as_ptr(), buf, n);
        printf(c"link in the mount out of it: \"%s\"\n".as_ptr(), buf);
        unlink(c"tomnt".as_ptr());
        unlink(c"mnt/totop".as_ptr());
        unlink(c"mnt/m.txt".as_ptr());

        // A read-only file system at ro: data.txt and sub/x.txt.
        get(c"ro/data.txt".as_ptr(), buf, n);
        printf(c"read-only file: \"%s\"\n".as_ptr(), buf);
        get(c"ro/sub/x.txt".as_ptr(), buf, n);
        printf(c"read-only file in a subdirectory: \"%s\"\n".as_ptr(), buf);
        printf(
            c"ro lists data.txt: %s, sub: %s\n".as_ptr(),
            yes(listed(c"ro".as_ptr(), c"data.txt".as_ptr())),
            yes(listed(c"ro".as_ptr(), c"sub".as_ptr())),
        );
        let fd = open(c"ro/data.txt".as_ptr(), O_RDONLY);
        let mut c = [0 as c_char; 5];
        printf(
            c"pread at 5: %s \"%.*s\", lseek to end: %ld\n".as_ptr(),
            res(pread(fd, c.as_mut_ptr().cast(), 4, 5) as c_int),
            4,
            c.as_ptr(),
            lseek(fd, 0, SEEK_END) as c_long,
        );
        close(fd);
        printf(
            c"open for writing: %s\n".as_ptr(),
            res(open(c"ro/data.txt".as_ptr(), O_RDWR)),
        );
        printf(
            c"create a file: %s\n".as_ptr(),
            res(open(
                c"ro/new.txt".as_ptr(),
                O_WRONLY | O_CREAT,
                0o644 as c_uint,
            )),
        );
        printf(
            c"mkdir: %s, unlink: %s, rmdir: %s\n".as_ptr(),
            res(mkdir(c"ro/d".as_ptr(), 0o755)),
            res(unlink(c"ro/data.txt".as_ptr())),
            res(rmdir(c"ro/sub".as_ptr())),
        );
        printf(
            c"rename within: %s, to the root: %s\n".as_ptr(),
            res(rename(c"ro/data.txt".as_ptr(), c"ro/y.txt".as_ptr())),
            res(rename(c"ro/data.txt".as_ptr(), c"y.txt".as_ptr())),
        );
        printf(
            c"truncate: %s\n".as_ptr(),
            res(truncate(c"ro/data.txt".as_ptr(), 0)),
        );
        printf(
            c"access R_OK: %s, W_OK: %s\n".as_ptr(),
            res(access(c"ro/data.txt".as_ptr(), R_OK)),
            res(access(c"ro/data.txt".as_ptr(), W_OK)),
        );
        printf(
            c"missing file: %s, file as directory: %s\n".as_ptr(),
            res(open(c"ro/none".as_ptr(), O_RDONLY)),
            res(open(c"ro/data.txt/x".as_ptr(), O_RDONLY)),
        );

        unlink(c"top.txt".as_ptr());
        0
    }
}
