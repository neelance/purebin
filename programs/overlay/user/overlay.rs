//! What a program sees when it changes its inputs: a variable's tree at
//! /in, a read-only tree at /store, and the root. Its changes go to its own
//! layer; the second run ("again") checks that they're gone and that the
//! inputs are as they were.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_uint, c_void};
use core::ptr::null_mut;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

/// musl's `DIR`, opaque.
#[repr(C)]
struct DIR {
    _private: [u8; 0],
}

/// `struct dirent` (musl).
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

/// `struct stat` (musl, arch/aarch64/bits/stat.h).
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
    fn __errno_location() -> *mut c_int;
    fn strcmp(a: *const c_char, b: *const c_char) -> c_int;
    fn strdup(s: *const c_char) -> *mut c_char;
    fn strlen(s: *const c_char) -> usize;
    fn qsort(
        base: *mut c_void,
        n: usize,
        size: usize,
        cmp: extern "C" fn(*const c_void, *const c_void) -> c_int,
    );
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn opendir(path: *const c_char) -> *mut DIR;
    fn readdir(d: *mut DIR) -> *mut dirent;
    fn closedir(d: *mut DIR) -> c_int;
    fn stat(path: *const c_char, st: *mut stat) -> c_int;
    fn unlink(path: *const c_char) -> c_int;
    fn rmdir(path: *const c_char) -> c_int;
    fn mkdir(path: *const c_char, mode: c_uint) -> c_int;
    fn symlink(target: *const c_char, path: *const c_char) -> c_int;
    fn rename(old: *const c_char, new: *const c_char) -> c_int;
    fn truncate(path: *const c_char, len: i64) -> c_int;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        off: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
}

const ENOENT: c_int = 2;
const EEXIST: c_int = 17;
const EXDEV: c_int = 18;
const ENOTDIR: c_int = 20;
const EISDIR: c_int = 21;
const EROFS: c_int = 30;
const ENOTEMPTY: c_int = 39;

const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 0o1;
const O_RDWR: c_int = 0o2;
const O_CREAT: c_int = 0o100;
const O_EXCL: c_int = 0o200;
const O_TRUNC: c_int = 0o1000;
const O_APPEND: c_int = 0o2000;

const PROT_READ: c_int = 1;
const PROT_WRITE: c_int = 2;
const MAP_SHARED: c_int = 1;

fn errno() -> c_int {
    unsafe { *__errno_location() }
}

fn name(e: c_int) -> *const c_char {
    match e {
        0 => c"ok",
        ENOENT => c"ENOENT",
        EEXIST => c"EEXIST",
        EXDEV => c"EXDEV",
        EROFS => c"EROFS",
        ENOTEMPTY => c"ENOTEMPTY",
        EISDIR => c"EISDIR",
        ENOTDIR => c"ENOTDIR",
        _ => c"other",
    }
    .as_ptr()
}

fn res(r: c_int) -> *const c_char {
    name(if r == 0 { 0 } else { errno() })
}

unsafe fn cat(path: *const c_char) {
    unsafe {
        let mut buf = [0 as c_char; 64];
        let fd = open(path, O_RDONLY);
        if fd < 0 {
            printf(c"  %s: %s\n".as_ptr(), path, name(errno()));
            return;
        }
        let n = read(fd, buf.as_mut_ptr().cast(), buf.len() - 1);
        close(fd);
        *buf.as_mut_ptr().offset(if n < 0 { 0 } else { n }) = 0;
        if n > 0 && *buf.as_ptr().offset(n - 1) == b'\n' as c_char {
            *buf.as_mut_ptr().offset(n - 1) = 0;
        }
        printf(c"  %s: \"%s\"\n".as_ptr(), path, buf.as_ptr());
    }
}

extern "C" fn cmp(a: *const c_void, b: *const c_void) -> c_int {
    unsafe { strcmp(*a.cast::<*const c_char>(), *b.cast::<*const c_char>()) }
}

unsafe fn ls(path: *const c_char) {
    unsafe {
        let d = opendir(path);
        if d.is_null() {
            printf(c"  ls %s: %s\n".as_ptr(), path, name(errno()));
            return;
        }
        let mut names: [*mut c_char; 64] = [null_mut(); 64];
        let mut n: c_int = 0;
        loop {
            let e = readdir(d);
            if e.is_null() || n >= 64 {
                break;
            }
            let d_name = (&raw const (*e).d_name).cast::<c_char>();
            if strcmp(d_name, c".".as_ptr()) != 0 && strcmp(d_name, c"..".as_ptr()) != 0 {
                names[n as usize] = strdup(d_name);
                n += 1;
            }
        }
        closedir(d);
        qsort(
            names.as_mut_ptr().cast(),
            n as usize,
            size_of::<*mut c_char>(),
            cmp,
        );
        printf(c"  ls %s:".as_ptr(), path);
        for i in 0..n as usize {
            printf(c" %s".as_ptr(), names[i]);
        }
        printf(c"\n".as_ptr());
    }
}

unsafe fn put(path: *const c_char, flags: c_int, data: *const c_char) {
    unsafe {
        let fd = open(path, flags, 0o644 as c_uint);
        if fd < 0 {
            printf(c"  write %s: %s\n".as_ptr(), path, name(errno()));
            return;
        }
        write(fd, data.cast(), strlen(data));
        close(fd);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        if argc > 1 && strcmp(*argv.add(1), c"again".as_ptr()) == 0 {
            printf(c"the next run: an empty layer, the inputs as they were\n".as_ptr());
            cat(c"/tmp/run1.txt".as_ptr());
            cat(c"/in/a.txt".as_ptr());
            cat(c"/in/b.txt".as_ptr());
            cat(c"/in/dir/x.txt".as_ptr());
            cat(c"/etc/greeting".as_ptr());
            ls(c"/in".as_ptr());
            return 0;
        }

        printf(c"the inputs\n".as_ptr());
        ls(c"/".as_ptr());
        ls(c"/in".as_ptr());

        printf(c"a file written in place (copied up)\n".as_ptr());
        let mut before: stat = core::mem::zeroed();
        let mut after: stat = core::mem::zeroed();
        stat(c"/in/a.txt".as_ptr(), &mut before);
        put(
            c"/in/a.txt".as_ptr(),
            O_WRONLY | O_APPEND,
            c"one more\n".as_ptr(),
        );
        stat(c"/in/a.txt".as_ptr(), &mut after);
        printf(
            c"  same st_dev and st_ino: %s\n".as_ptr(),
            if before.st_dev == after.st_dev && before.st_ino == after.st_ino {
                c"yes"
            } else {
                c"no"
            }
            .as_ptr(),
        );
        cat(c"/in/a.txt".as_ptr());

        printf(c"a file deleted, then made again\n".as_ptr());
        printf(
            c"  unlink: %s\n".as_ptr(),
            res(unlink(c"/in/b.txt".as_ptr())),
        );
        cat(c"/in/b.txt".as_ptr());
        ls(c"/in".as_ptr());
        put(
            c"/in/b.txt".as_ptr(),
            O_WRONLY | O_CREAT | O_EXCL,
            c"a new b\n".as_ptr(),
        );
        cat(c"/in/b.txt".as_ptr());

        printf(c"a directory deleted, then made again (empty)\n".as_ptr());
        printf(
            c"  rmdir with a file in it: %s\n".as_ptr(),
            res(rmdir(c"/in/dir".as_ptr())),
        );
        printf(
            c"  unlink dir/x.txt: %s, rmdir: %s\n".as_ptr(),
            res(unlink(c"/in/dir/x.txt".as_ptr())),
            res(rmdir(c"/in/dir".as_ptr())),
        );
        printf(
            c"  a link to sub in its place: %s\n".as_ptr(),
            res(symlink(c"sub".as_ptr(), c"/in/dir".as_ptr())),
        );
        cat(c"/in/dir/y.txt".as_ptr());
        printf(
            c"  unlink the link: %s\n".as_ptr(),
            res(unlink(c"/in/dir".as_ptr())),
        );
        printf(
            c"  mkdir: %s\n".as_ptr(),
            res(mkdir(c"/in/dir".as_ptr(), 0o755)),
        );
        ls(c"/in/dir".as_ptr());
        cat(c"/in/dir/x.txt".as_ptr());

        printf(c"renames\n".as_ptr());
        printf(
            c"  c.txt -> d.txt: %s\n".as_ptr(),
            res(rename(c"/in/c.txt".as_ptr(), c"/in/d.txt".as_ptr())),
        );
        cat(c"/in/c.txt".as_ptr());
        cat(c"/in/d.txt".as_ptr());
        printf(
            c"  a directory with entries below: %s\n".as_ptr(),
            res(rename(c"/in/sub".as_ptr(), c"/in/sub2".as_ptr())),
        );
        printf(
            c"  into a new directory: %s\n".as_ptr(),
            res((mkdir(c"/in/new".as_ptr(), 0o755) != 0
                || rename(c"/in/sub/y.txt".as_ptr(), c"/in/new/y.txt".as_ptr()) != 0)
                as c_int),
        );
        ls(c"/in/sub".as_ptr());
        ls(c"/in/new".as_ptr());
        printf(
            c"  a link, l -> m: %s\n".as_ptr(),
            res(rename(c"/in/l".as_ptr(), c"/in/m".as_ptr())),
        );
        cat(c"/in/m".as_ptr());

        printf(c"a file truncated by path (copied up)\n".as_ptr());
        printf(
            c"  to 3 bytes: %s\n".as_ptr(),
            res(truncate(c"/in/f.txt".as_ptr(), 3)),
        );
        cat(c"/in/f.txt".as_ptr());

        printf(c"a file mapped shared and written\n".as_ptr());
        let fd = open(c"/in/e.txt".as_ptr(), O_RDWR);
        let m = mmap(null_mut(), 4, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0).cast::<c_char>();
        *m = b'F' as c_char;
        munmap(m.cast(), 4);
        close(fd);
        cat(c"/in/e.txt".as_ptr());

        printf(c"the read-only mount\n".as_ptr());
        cat(c"/store/s.txt".as_ptr());
        put(c"/store/s.txt".as_ptr(), O_WRONLY | O_APPEND, c"x".as_ptr());
        printf(
            c"  mkdir: %s, unlink: %s\n".as_ptr(),
            res(mkdir(c"/store/d".as_ptr(), 0o755)),
            res(unlink(c"/store/s.txt".as_ptr())),
        );

        printf(c"the root\n".as_ptr());
        put(
            c"/etc/greeting".as_ptr(),
            O_WRONLY | O_TRUNC,
            c"bye\n".as_ptr(),
        );
        cat(c"/etc/greeting".as_ptr());
        put(
            c"/tmp/run1.txt".as_ptr(),
            O_WRONLY | O_CREAT,
            c"written\n".as_ptr(),
        );
        ls(c"/in".as_ptr());
        0
    }
}
