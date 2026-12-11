//! links: symbolic links, checked against Linux. Each line prints what
//! happened (an errno name, a target, file contents), so expected.txt comes
//! from running this binary on a real Linux kernel in a temporary directory
//! (paths are relative). See ../NOTES.md.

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
    fn snprintf(s: *mut c_char, n: usize, format: *const c_char, ...) -> c_int;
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
    fn write(fd: c_int, buf: *const c_char, n: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn opendir(path: *const c_char) -> *mut DIR;
    fn readdir(d: *mut DIR) -> *mut dirent;
    fn closedir(d: *mut DIR) -> c_int;
    fn stat(path: *const c_char, st: *mut stat) -> c_int;
    fn lstat(path: *const c_char, st: *mut stat) -> c_int;
    fn readlink(path: *const c_char, buf: *mut c_char, n: usize) -> isize;
    fn symlink(target: *const c_char, path: *const c_char) -> c_int;
    fn mkdir(path: *const c_char, mode: c_uint) -> c_int;
    fn rmdir(path: *const c_char) -> c_int;
    fn rename(old: *const c_char, new: *const c_char) -> c_int;
    fn unlink(path: *const c_char) -> c_int;
}

const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 0o1;
const O_CREAT: c_int = 0o100;
const O_EXCL: c_int = 0o200;
const O_TRUNC: c_int = 0o1000;
#[cfg(target_arch = "aarch64")]
const O_NOFOLLOW: c_int = 0o100000;
#[cfg(target_arch = "x86_64")]
const O_NOFOLLOW: c_int = 0o400000;
const ENOENT: c_int = 2;
const EEXIST: c_int = 17;
const ENOTDIR: c_int = 20;
const EISDIR: c_int = 21;
const EINVAL: c_int = 22;
const ELOOP: c_int = 40;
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

fn err(e: c_int) -> *const c_char {
    match e {
        ENOENT => c"ENOENT",
        EEXIST => c"EEXIST",
        EINVAL => c"EINVAL",
        ELOOP => c"ELOOP",
        ENOTDIR => c"ENOTDIR",
        EISDIR => c"EISDIR",
        _ => c"other",
    }
    .as_ptr()
}
fn res(r: c_long) -> *const c_char {
    if r < 0 { err(errno()) } else { c"ok".as_ptr() }
}

unsafe fn put(path: *const c_char, text: *const c_char) {
    unsafe {
        let fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0o644);
        write(fd, text, strlen(text));
        close(fd);
    }
}
unsafe fn get(path: *const c_char) -> *const c_char {
    static mut BUF: [c_char; 64] = [0; 64];
    unsafe {
        let buf = (&raw mut BUF).cast::<c_char>();
        let fd = open(path, O_RDONLY);
        if fd < 0 {
            return err(errno());
        }
        let n = read(fd, buf, 64 - 1);
        *buf.offset(if n < 0 { 0 } else { n }) = 0;
        close(fd);
        buf
    }
}
unsafe fn link_of(path: *const c_char) -> *const c_char {
    static mut BUF: [c_char; 64] = [0; 64];
    unsafe {
        let buf = (&raw mut BUF).cast::<c_char>();
        let n = readlink(path, buf, 64 - 1);
        if n < 0 {
            return err(errno());
        }
        *buf.offset(n) = 0;
        buf
    }
}
unsafe fn kind(path: *const c_char, follow: bool) -> *const c_char {
    let mut st = core::mem::MaybeUninit::<stat>::uninit();
    unsafe {
        if (if follow {
            stat(path, st.as_mut_ptr())
        } else {
            lstat(path, st.as_mut_ptr())
        }) < 0
        {
            return err(errno());
        }
        let fmt = st.assume_init_ref().st_mode & S_IFMT;
        if fmt == S_IFLNK {
            c"link"
        } else if fmt == S_IFDIR {
            c"dir"
        } else if fmt == S_IFREG {
            c"file"
        } else {
            c"other"
        }
        .as_ptr()
    }
}
unsafe extern "C" fn cmp(a: *const c_void, b: *const c_void) -> c_int {
    unsafe { strcmp(*a.cast::<*const c_char>(), *b.cast::<*const c_char>()) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        put(c"target.txt".as_ptr(), c"the target".as_ptr());
        printf(
            c"symlink: %s\n".as_ptr(),
            res(symlink(c"target.txt".as_ptr(), c"link1".as_ptr()).into()),
        );
        printf(c"readlink: %s\n".as_ptr(), link_of(c"link1".as_ptr()));
        printf(c"read through it: %s\n".as_ptr(), get(c"link1".as_ptr()));
        let mut st = core::mem::MaybeUninit::<stat>::uninit();
        lstat(c"link1".as_ptr(), st.as_mut_ptr());
        printf(
            c"lstat: %s, size %ld; stat: %s\n".as_ptr(),
            kind(c"link1".as_ptr(), false),
            (*st.as_ptr()).st_size as c_long,
            kind(c"link1".as_ptr(), true),
        );
        printf(
            c"symlink over it: %s\n".as_ptr(),
            res(symlink(c"x".as_ptr(), c"link1".as_ptr()).into()),
        );
        printf(
            c"readlink of a file: %s, of nothing: %s\n".as_ptr(),
            link_of(c"target.txt".as_ptr()),
            link_of(c"none".as_ptr()),
        );

        printf(
            c"dangling: symlink %s, stat %s, lstat %s, readlink %s\n".as_ptr(),
            res(symlink(c"missing.txt".as_ptr(), c"dangle".as_ptr()).into()),
            kind(c"dangle".as_ptr(), true),
            kind(c"dangle".as_ptr(), false),
            link_of(c"dangle".as_ptr()),
        );
        let fd = open(c"dangle".as_ptr(), O_WRONLY | O_CREAT, 0o644);
        printf(
            c"create through it: %s, missing.txt now: %s\n".as_ptr(),
            res(fd.into()),
            kind(c"missing.txt".as_ptr(), true),
        );
        close(fd);
        printf(
            c"create through it with O_EXCL: %s\n".as_ptr(),
            res(open(c"link1".as_ptr(), O_WRONLY | O_CREAT | O_EXCL, 0o644).into()),
        );

        mkdir(c"d".as_ptr(), 0o755);
        put(c"d/f.txt".as_ptr(), c"in d".as_ptr());
        symlink(c"d".as_ptr(), c"dlink".as_ptr());
        printf(
            c"through a directory link: %s; stat dlink: %s\n".as_ptr(),
            get(c"dlink/f.txt".as_ptr()),
            kind(c"dlink".as_ptr(), true),
        );
        printf(
            c"dlink/../target.txt: %s\n".as_ptr(),
            get(c"dlink/../target.txt".as_ptr()),
        );
        symlink(c"b".as_ptr(), c"a".as_ptr());
        symlink(c"c".as_ptr(), c"b".as_ptr());
        symlink(c"target.txt".as_ptr(), c"c".as_ptr());
        printf(c"chain a->b->c->target: %s\n".as_ptr(), get(c"a".as_ptr()));
        symlink(c"loop2".as_ptr(), c"loop1".as_ptr());
        symlink(c"loop1".as_ptr(), c"loop2".as_ptr());
        printf(
            c"loop: open %s, stat %s, lstat %s\n".as_ptr(),
            res(open(c"loop1".as_ptr(), O_RDONLY).into()),
            kind(c"loop1".as_ptr(), true),
            kind(c"loop1".as_ptr(), false),
        );
        printf(
            c"O_NOFOLLOW on a link: %s, on a file: %s\n".as_ptr(),
            res(open(c"link1".as_ptr(), O_RDONLY | O_NOFOLLOW).into()),
            res(open(c"target.txt".as_ptr(), O_RDONLY | O_NOFOLLOW).into()),
        );
        mkdir(c"sub".as_ptr(), 0o755);
        symlink(c"../target.txt".as_ptr(), c"sub/up".as_ptr());
        printf(
            c"relative ../ target: %s\n".as_ptr(),
            get(c"sub/up".as_ptr()),
        );
        symlink(c"/nonexistent/x".as_ptr(), c"abs".as_ptr());
        printf(
            c"absolute dangling: stat %s, readlink %s\n".as_ptr(),
            kind(c"abs".as_ptr(), true),
            link_of(c"abs".as_ptr()),
        );
        printf(
            c"trailing slash: link to file %s, link to dir %s\n".as_ptr(),
            kind(c"link1/".as_ptr(), true),
            kind(c"dlink/".as_ptr(), true),
        );
        printf(
            c"lstat dlink/f.txt: %s\n".as_ptr(),
            kind(c"dlink/f.txt".as_ptr(), false),
        );
        printf(
            c"mkdir over a link: %s\n".as_ptr(),
            res(mkdir(c"dlink".as_ptr(), 0o755).into()),
        );
        printf(
            c"empty target: %s\n".as_ptr(),
            res(symlink(c"".as_ptr(), c"empty".as_ptr()).into()),
        );

        printf(
            c"rename a link: %s, readlink new: %s, old: %s\n".as_ptr(),
            res(rename(c"dlink".as_ptr(), c"dlink2".as_ptr()).into()),
            link_of(c"dlink2".as_ptr()),
            kind(c"dlink".as_ptr(), false),
        );
        printf(
            c"unlink a link: %s, link %s, target %s\n".as_ptr(),
            res(unlink(c"link1".as_ptr()).into()),
            kind(c"link1".as_ptr(), false),
            kind(c"target.txt".as_ptr(), false),
        );
        printf(
            c"rmdir a link to a dir: %s\n".as_ptr(),
            res(rmdir(c"dlink2".as_ptr()).into()),
        );

        // Directory listing types (sorted: Linux lists in hash order).
        let dir = opendir(c".".as_ptr());
        let mut names = [core::ptr::null_mut::<c_char>(); 64];
        let mut n: c_int = 0;
        loop {
            let e = readdir(dir);
            if e.is_null() || n >= 64 {
                break;
            }
            let name = (*e).d_name.as_ptr();
            if *name == b'.' as c_char || strcmp(name, c"links".as_ptr()) == 0 {
                continue;
            }
            let s = malloc(80);
            let t = (*e).d_type;
            snprintf(
                s,
                80,
                c"%s:%s".as_ptr(),
                name,
                if t == DT_LNK {
                    c"lnk"
                } else if t == DT_DIR {
                    c"dir"
                } else if t == DT_REG {
                    c"reg"
                } else {
                    c"?"
                }
                .as_ptr(),
            );
            *names.as_mut_ptr().offset(n as isize) = s;
            n += 1;
        }
        closedir(dir);
        qsort(
            names.as_mut_ptr().cast(),
            n as usize,
            size_of::<*mut c_char>(),
            cmp,
        );
        printf(c"listing:".as_ptr());
        for i in 0..n {
            printf(c" %s".as_ptr(), *names.as_ptr().offset(i as isize));
        }
        printf(c"\n".as_ptr());
        0
    }
}
