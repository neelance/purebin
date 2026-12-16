//! Makes each file syscall once on a directory of its own under `/d`,
//! which nothing looked into before, and prints what happened. Each is a
//! tree mounted there. The kernel runs it with all of them there and with
//! all of them coming late: both must print the same.
//! `ops list` lists `/d` alone, `ops gone` looks into a tree that can't be had.
//! `ops again` is what it execs at its end.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_uint};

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
    fn fflush(stream: *mut c_char) -> c_int;
    fn strcmp(a: *const c_char, b: *const c_char) -> c_int;
    fn strlen(s: *const c_char) -> usize;
    fn __errno_location() -> *mut c_int;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn openat(dir: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
    fn read(fd: c_int, buf: *mut c_char, n: usize) -> isize;
    fn write(fd: c_int, buf: *const c_char, n: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn opendir(path: *const c_char) -> *mut DIR;
    fn readdir(d: *mut DIR) -> *mut dirent;
    fn closedir(d: *mut DIR) -> c_int;
    fn stat(path: *const c_char, st: *mut stat) -> c_int;
    fn lstat(path: *const c_char, st: *mut stat) -> c_int;
    fn access(path: *const c_char, mode: c_int) -> c_int;
    fn chdir(path: *const c_char) -> c_int;
    fn truncate(path: *const c_char, len: i64) -> c_int;
    fn readlink(path: *const c_char, buf: *mut c_char, n: usize) -> isize;
    fn symlink(target: *const c_char, path: *const c_char) -> c_int;
    fn mkdir(path: *const c_char, mode: c_uint) -> c_int;
    fn rmdir(path: *const c_char) -> c_int;
    fn rename(old: *const c_char, new: *const c_char) -> c_int;
    fn unlink(path: *const c_char) -> c_int;
    fn execv(path: *const c_char, argv: *const *const c_char) -> c_int;
}

const O_WRONLY: c_int = 0o1;
const O_CREAT: c_int = 0o100;
const O_APPEND: c_int = 0o2000;

type Str = *const c_char;

/// `ok`, or the errno's number.
unsafe fn res(what: Str, r: c_long) {
    unsafe {
        match r {
            0.. => printf(c"%s: ok\n".as_ptr(), what),
            _ => printf(c"%s: errno %d\n".as_ptr(), what, *__errno_location()),
        };
    }
}

unsafe fn kind(path: Str, follow: bool) {
    let mut st = core::mem::MaybeUninit::<stat>::uninit();
    unsafe {
        let r = if follow {
            stat(path, st.as_mut_ptr())
        } else {
            lstat(path, st.as_mut_ptr())
        };
        if r < 0 {
            return res(path, r.into());
        }
        let st = st.assume_init_ref();
        printf(c"%s: mode %o, %ld bytes\n".as_ptr(), path, st.st_mode, st.st_size as c_long);
    }
}

/// Prints what descriptor `fd`, opened at `what`, reads.
unsafe fn show(what: Str, fd: c_int) {
    let mut buf = [0 as c_char; 64];
    unsafe {
        if fd < 0 {
            return res(what, fd.into());
        }
        let n = read(fd, buf.as_mut_ptr(), buf.len());
        close(fd);
        printf(c"%s: \"%.*s\"\n".as_ptr(), what, n.max(0) as c_int, buf.as_ptr());
    }
}

unsafe fn get(path: Str) {
    unsafe { show(path, open(path, 0)) }
}

unsafe fn put(path: Str, flags: c_int, text: Str) {
    unsafe {
        let fd = open(path, O_WRONLY | flags, 0o644);
        res(path, fd.into());
        write(fd, text, strlen(text));
        close(fd);
    }
}

unsafe fn list(path: Str) {
    unsafe {
        let d = opendir(path);
        if d.is_null() {
            return res(path, -1);
        }
        printf(c"%s lists:".as_ptr(), path);
        loop {
            let e = readdir(d);
            if e.is_null() {
                break;
            }
            printf(c" %s(%d)".as_ptr(), (*e).d_name.as_ptr(), (*e).d_type as c_int);
        }
        closedir(d);
        printf(c"\n".as_ptr());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const Str) -> c_int {
    unsafe {
        if argc > 1 && strcmp(*argv.add(1), c"again".as_ptr()) == 0 {
            printf(c"exec: ok\n".as_ptr());
            return 0;
        }
        if argc > 1 && strcmp(*argv.add(1), c"list".as_ptr()) == 0 {
            list(c"/d".as_ptr());
            return 0;
        }
        if argc > 1 {
            kind(c"/d/gone".as_ptr(), true);
            kind(c"/d/gone/f".as_ptr(), true);
            get(c"/d/gone/f".as_ptr());
            list(c"/d/gone".as_ptr());
            res(c"mkdir /d/gone/new".as_ptr(), mkdir(c"/d/gone/new".as_ptr(), 0o755).into());
            return 0;
        }
        // Looking.
        kind(c"/d/untouched".as_ptr(), true);
        kind(c"/d/stat/f".as_ptr(), true);
        kind(c"/d/missing/none".as_ptr(), true);
        kind(c"/d/notdir/f/x".as_ptr(), true);
        kind(c"/d/lstat/link".as_ptr(), false);
        kind(c"/d/link/to-target".as_ptr(), true);
        get(c"/d/open/f".as_ptr());
        get(c"/d/deep/a/b/f".as_ptr());
        get(c"/d/dotdot/sub/../f".as_ptr());
        list(c"/d/list".as_ptr());
        res(c"access /d/access/f".as_ptr(), access(c"/d/access/f".as_ptr(), 0).into());
        let mut buf = [0 as c_char; 64];
        let n = readlink(c"/d/readlink/link".as_ptr(), buf.as_mut_ptr(), buf.len());
        printf(c"readlink: %.*s\n".as_ptr(), n.max(0) as c_int, buf.as_ptr());
        let dir = open(c"/d/openat".as_ptr(), 0);
        show(c"openat sub/f".as_ptr(), openat(dir, c"sub/f".as_ptr(), 0));
        close(dir);
        res(c"chdir /d/chdir/sub".as_ptr(), chdir(c"/d/chdir/sub".as_ptr()).into());
        get(c"f".as_ptr());
        res(c"chdir /".as_ptr(), chdir(c"/".as_ptr()).into());

        // Changing.
        res(c"mkdir /d/mkdir/new".as_ptr(), mkdir(c"/d/mkdir/new".as_ptr(), 0o755).into());
        res(c"mkdir /d/mkdir/sub".as_ptr(), mkdir(c"/d/mkdir/sub".as_ptr(), 0o755).into());
        list(c"/d/mkdir".as_ptr());
        put(c"/d/create/new".as_ptr(), O_CREAT, c"new".as_ptr());
        list(c"/d/create".as_ptr());
        put(c"/d/append/f".as_ptr(), O_APPEND, c"+".as_ptr());
        get(c"/d/append/f".as_ptr());
        res(c"truncate /d/truncate/f".as_ptr(), truncate(c"/d/truncate/f".as_ptr(), 1).into());
        get(c"/d/truncate/f".as_ptr());
        res(c"symlink /d/symlink/new".as_ptr(), symlink(c"f".as_ptr(), c"/d/symlink/new".as_ptr()).into());
        get(c"/d/symlink/new".as_ptr());
        res(c"unlink /d/unlink/f".as_ptr(), unlink(c"/d/unlink/f".as_ptr()).into());
        list(c"/d/unlink".as_ptr());
        res(c"rename /d/rename/f".as_ptr(), rename(c"/d/rename/f".as_ptr(), c"/d/rename/sub/g".as_ptr()).into());
        list(c"/d/rename".as_ptr());
        get(c"/d/rename/sub/g".as_ptr());
        // Whether a directory is empty takes its entries.
        res(c"rmdir /d/rmdir/full".as_ptr(), rmdir(c"/d/rmdir/full".as_ptr()).into());
        res(c"rmdir /d/rmdir/empty".as_ptr(), rmdir(c"/d/rmdir/empty".as_ptr()).into());
        list(c"/d/rmdir".as_ptr());
        list(c"/d".as_ptr());

        fflush(core::ptr::null_mut());
        let again = [c"ops".as_ptr(), c"again".as_ptr(), core::ptr::null()];
        execv(c"/d/exec/ops".as_ptr(), again.as_ptr());
        res(c"exec".as_ptr(), -1);
        1
    }
}
