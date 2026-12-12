//! edgecases: Linux behaviors purebin got wrong, found by comparing it with
//! gVisor and Starnix. Each line prints what the kernel actually did, so
//! expected.txt comes from running this binary on a real Linux kernel (in a
//! temporary directory: paths are relative). See ../NOTES.md.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void};
use core::ptr::{null, null_mut};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[repr(C)]
struct FILE {
    _opaque: [u8; 0],
}

#[repr(C)]
struct DIR {
    _opaque: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct timespec {
    tv_sec: c_long,
    tv_nsec: c_long,
}

/// musl's `struct stat` for aarch64 (arch/aarch64/bits/stat.h).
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
    __pad: c_ulong,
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

#[repr(C)]
struct dirent {
    d_ino: u64,
    d_off: i64,
    d_reclen: u16,
    d_type: u8,
    d_name: [c_char; 256],
}

#[repr(C)]
struct iovec {
    iov_base: *mut c_void,
    iov_len: usize,
}

/// Not packed on aarch64 (only on x86_64): 16 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct epoll_event {
    events: u32,
    data: u64,
}

/// musl's pthread_mutex_t on 64-bit: 40 bytes; PTHREAD_MUTEX_INITIALIZER is zeros.
#[repr(C)]
struct pthread_mutex_t {
    __i: [c_int; 10],
}

/// musl's pthread_cond_t: 48 bytes; PTHREAD_COND_INITIALIZER is zeros.
#[repr(C)]
struct pthread_cond_t {
    __i: [c_int; 12],
}

#[allow(non_camel_case_types)]
type pthread_t = c_ulong;

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    static mut stdout: *mut FILE;
    fn __errno_location() -> *mut c_int;
    fn printf(format: *const c_char, ...) -> c_int;
    fn snprintf(s: *mut c_char, n: usize, format: *const c_char, ...) -> c_int;
    fn fflush(f: *mut FILE) -> c_int;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
    fn pread(fd: c_int, buf: *mut c_void, n: usize, off: i64) -> isize;
    fn pwrite(fd: c_int, buf: *const c_void, n: usize, off: i64) -> isize;
    fn readv(fd: c_int, iov: *const iovec, n: c_int) -> isize;
    fn writev(fd: c_int, iov: *const iovec, n: c_int) -> isize;
    fn lseek(fd: c_int, off: i64, whence: c_int) -> i64;
    fn ftruncate(fd: c_int, len: i64) -> c_int;
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    fn ioctl(fd: c_int, request: c_int, ...) -> c_int;
    fn dup(fd: c_int) -> c_int;
    fn dup2(old: c_int, new: c_int) -> c_int;
    fn dup3(old: c_int, new: c_int, flags: c_int) -> c_int;
    fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
    fn mkdir(path: *const c_char, mode: c_uint) -> c_int;
    fn rmdir(path: *const c_char) -> c_int;
    fn unlink(path: *const c_char) -> c_int;
    fn rename(old: *const c_char, new: *const c_char) -> c_int;
    fn stat(path: *const c_char, st: *mut stat) -> c_int;
    fn fstat(fd: c_int, st: *mut stat) -> c_int;
    fn opendir(path: *const c_char) -> *mut DIR;
    fn readdir(d: *mut DIR) -> *mut dirent;
    fn rewinddir(d: *mut DIR);
    fn closedir(d: *mut DIR) -> c_int;
    fn epoll_create1(flags: c_int) -> c_int;
    fn epoll_ctl(ep: c_int, op: c_int, fd: c_int, ev: *mut epoll_event) -> c_int;
    fn epoll_wait(ep: c_int, evs: *mut epoll_event, n: c_int, timeout: c_int) -> c_int;
    fn eventfd(initval: c_uint, flags: c_int) -> c_int;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        off: i64,
    ) -> *mut c_void;
    fn usleep(us: c_uint) -> c_int;
    fn clock_gettime(clk: c_int, ts: *mut timespec) -> c_int;
    fn clock_getres(clk: c_int, ts: *mut timespec) -> c_int;
    fn clock_nanosleep(clk: c_int, flags: c_int, req: *const timespec, rem: *mut timespec)
    -> c_int;
    fn getauxval(t: c_ulong) -> c_ulong;
    fn signal(sig: c_int, handler: usize) -> usize;
    fn syscall(nr: c_long, ...) -> c_long;
    fn memset(p: *mut c_void, c: c_int, n: usize) -> *mut c_void;
    fn strcmp(a: *const c_char, b: *const c_char) -> c_int;
    fn strcpy(d: *mut c_char, s: *const c_char) -> *mut c_char;
    fn strcat(d: *mut c_char, s: *const c_char) -> *mut c_char;
    fn strlen(s: *const c_char) -> usize;
    fn qsort(
        base: *mut c_void,
        n: usize,
        size: usize,
        cmp: unsafe extern "C" fn(*const c_void, *const c_void) -> c_int,
    );
    fn pthread_create(
        t: *mut pthread_t,
        attr: *const c_void,
        f: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        arg: *mut c_void,
    ) -> c_int;
    fn pthread_join(t: pthread_t, ret: *mut *mut c_void) -> c_int;
    fn pthread_mutex_lock(m: *mut pthread_mutex_t) -> c_int;
    fn pthread_mutex_unlock(m: *mut pthread_mutex_t) -> c_int;
    fn pthread_cond_wait(c: *mut pthread_cond_t, m: *mut pthread_mutex_t) -> c_int;
    fn pthread_cond_broadcast(c: *mut pthread_cond_t) -> c_int;
}

// errno values (generic, as on aarch64).
const EPERM: c_int = 1;
const ENOENT: c_int = 2;
const EBADF: c_int = 9;
const EAGAIN: c_int = 11;
const ENOMEM: c_int = 12;
const EFAULT: c_int = 14;
const EBUSY: c_int = 16;
const EEXIST: c_int = 17;
const ENOTDIR: c_int = 20;
const EISDIR: c_int = 21;
const EINVAL: c_int = 22;
const ENOTTY: c_int = 25;
const ESPIPE: c_int = 29;
const EPIPE: c_int = 32;
const ENAMETOOLONG: c_int = 36;
const ENOSYS: c_int = 38;
const ENOTEMPTY: c_int = 39;
const ETIMEDOUT: c_int = 110;

// fcntl.h (aarch64's O_DIRECTORY differs from x86's).
const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 0o1;
const O_RDWR: c_int = 0o2;
const O_CREAT: c_int = 0o100;
const O_TRUNC: c_int = 0o1000;
const O_APPEND: c_int = 0o2000;
const O_NONBLOCK: c_int = 0o4000;
#[cfg(target_arch = "aarch64")]
const O_DIRECTORY: c_int = 0o40000;
#[cfg(target_arch = "x86_64")]
const O_DIRECTORY: c_int = 0o200000;
const O_CLOEXEC: c_int = 0o2000000;
const O_PATH: c_int = 0o10000000;
const O_SEARCH: c_int = O_PATH;
const O_ACCMODE: c_int = 0o3 | O_SEARCH;
const F_DUPFD: c_int = 0;
const F_GETFD: c_int = 1;
const F_GETFL: c_int = 3;
const F_SETFL: c_int = 4;
const F_DUPFD_CLOEXEC: c_int = 1030;
const TCGETS: c_int = 0x5401;
const FIONCLEX: c_int = 0x5450;
const FIOCLEX: c_int = 0x5451;
const SEEK_SET: c_int = 0;
const SEEK_CUR: c_int = 1;

const EFD_NONBLOCK: c_int = O_NONBLOCK;
const EPOLLIN: u32 = 0x001;
const EPOLLOUT: u32 = 0x004;
const EPOLLONESHOT: u32 = 1 << 30;
const EPOLLET: u32 = 1 << 31;
const EPOLL_CTL_ADD: c_int = 1;
const EPOLL_CTL_DEL: c_int = 2;
const EPOLL_CTL_MOD: c_int = 3;

const PROT_READ: c_int = 1;
const PROT_WRITE: c_int = 2;
const MAP_PRIVATE: c_int = 0x02;
const MAP_ANONYMOUS: c_int = 0x20;
const MAP_FIXED_NOREPLACE: c_int = 0x100000;
const MAP_FAILED: *mut c_void = !0usize as *mut c_void;

const FUTEX_WAIT: c_int = 0;
const FUTEX_WAKE: c_int = 1;
const FUTEX_CMP_REQUEUE: c_int = 4;
const FUTEX_WAIT_BITSET: c_int = 9;
const FUTEX_PRIVATE_FLAG: c_int = 128;
const FUTEX_BITSET_MATCH_ANY: c_uint = 0xffffffff;

// aarch64's (the generic) syscall numbers.
#[cfg(target_arch = "aarch64")]
const SYS_GETDENTS64: c_long = 61;
#[cfg(target_arch = "x86_64")]
const SYS_GETDENTS64: c_long = 217;
#[cfg(target_arch = "aarch64")]
const SYS_FUTEX: c_long = 98;
#[cfg(target_arch = "x86_64")]
const SYS_FUTEX: c_long = 202;
#[cfg(target_arch = "aarch64")]
const SYS_CLOCK_GETTIME: c_long = 113;
#[cfg(target_arch = "x86_64")]
const SYS_CLOCK_GETTIME: c_long = 228;
#[cfg(target_arch = "aarch64")]
const SYS_CLOCK_GETRES: c_long = 114;
#[cfg(target_arch = "x86_64")]
const SYS_CLOCK_GETRES: c_long = 229;
#[cfg(target_arch = "aarch64")]
const SYS_BRK: c_long = 214;
#[cfg(target_arch = "x86_64")]
const SYS_BRK: c_long = 12;

const CLOCK_MONOTONIC: c_int = 1;
const TIMER_ABSTIME: c_int = 1;
const AT_SYSINFO_EHDR: c_ulong = 33;
const SIGPIPE: c_int = 13;
const SIG_IGN: usize = 1;
const DT_DIR: u8 = 4;
const S_IFMT: c_uint = 0o170000;
const S_IFDIR: c_uint = 0o040000;

fn s_isdir(mode: c_uint) -> bool {
    mode & S_IFMT == S_IFDIR
}

fn errno() -> c_int {
    unsafe { *__errno_location() }
}

fn err(e: c_int) -> *const c_char {
    match e {
        0 => c"ok",
        EPERM => c"EPERM",
        ENOENT => c"ENOENT",
        EBUSY => c"EBUSY",
        ESPIPE => c"ESPIPE",
        EPIPE => c"EPIPE",
        EBADF => c"EBADF",
        EAGAIN => c"EAGAIN",
        EFAULT => c"EFAULT",
        EEXIST => c"EEXIST",
        ENOTDIR => c"ENOTDIR",
        EISDIR => c"EISDIR",
        EINVAL => c"EINVAL",
        ENOTTY => c"ENOTTY",
        ENOSYS => c"ENOSYS",
        ENAMETOOLONG => c"ENAMETOOLONG",
        ENOTEMPTY => c"ENOTEMPTY",
        ETIMEDOUT => c"ETIMEDOUT",
        _ => c"other",
    }
    .as_ptr()
}

/// Result of a raw syscall-style call: "ok" or the errno's name.
fn res(r: c_long) -> *const c_char {
    if r < 0 { err(errno()) } else { c"ok".as_ptr() }
}

fn yes_no(b: bool) -> *const c_char {
    if b { c"yes".as_ptr() } else { c"no".as_ptr() }
}

fn ts_zero() -> timespec {
    timespec {
        tv_sec: 0,
        tv_nsec: 0,
    }
}

fn now_ms() -> c_long {
    let mut ts = ts_zero();
    unsafe { clock_gettime(CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec * 1000 + ts.tv_nsec / 1000000
}

unsafe fn slurp(path: *const c_char, buf: *mut c_char, n: usize) {
    unsafe {
        let fd = open(path, O_RDONLY);
        let got = read(fd, buf.cast(), n - 1);
        *buf.add(if got < 0 { 0 } else { got as usize }) = 0;
        close(fd);
    }
}

/// A one-byte scratch buffer (C's `(char[1]){0}`).
fn byte() -> [c_char; 1] {
    [0]
}

// --- futex: condition variable broadcast (musl uses FUTEX_REQUEUE) ---
static mut MU: pthread_mutex_t = pthread_mutex_t { __i: [0; 10] };
static mut CV: pthread_cond_t = pthread_cond_t { __i: [0; 12] };
static mut GO_FLAG: c_int = 0;
static mut WAITING: c_int = 0;
static mut WOKE: c_int = 0;

unsafe extern "C" fn waiter(_arg: *mut c_void) -> *mut c_void {
    unsafe {
        pthread_mutex_lock(&raw mut MU);
        *&raw mut WAITING += 1;
        while *&raw const GO_FLAG == 0 {
            pthread_cond_wait(&raw mut CV, &raw mut MU);
        }
        *&raw mut WOKE += 1;
        pthread_mutex_unlock(&raw mut MU);
        null_mut()
    }
}

unsafe fn cond_broadcast() {
    unsafe {
        let mut t: [pthread_t; 4] = [0; 4];
        for i in 0..4 {
            pthread_create(&mut t[i], null(), waiter, null_mut());
        }
        loop {
            pthread_mutex_lock(&raw mut MU);
            let w = *&raw const WAITING;
            pthread_mutex_unlock(&raw mut MU);
            if w == 4 {
                break;
            }
            usleep(1000);
        }
        usleep(5000); // let all four reach pthread_cond_wait
        pthread_mutex_lock(&raw mut MU);
        *&raw mut GO_FLAG = 1;
        pthread_cond_broadcast(&raw mut CV);
        pthread_mutex_unlock(&raw mut MU);
        for i in 0..4 {
            pthread_join(t[i], null_mut());
        }
        printf(c"cond broadcast: %d of 4 woke\n".as_ptr(), *&raw const WOKE);
    }
}

// --- futex: a requeue that wakes 0 threads wakes none (unlike FUTEX_WAKE) ---
static mut FROM: c_int = 0;
static mut TO: c_int = 0;

unsafe extern "C" fn from_waiter(_arg: *mut c_void) -> *mut c_void {
    unsafe {
        let p = &raw mut FROM;
        syscall(SYS_FUTEX, p, FUTEX_WAIT | FUTEX_PRIVATE_FLAG, 0, null::<timespec>());
        null_mut()
    }
}

unsafe fn futex_requeue_none() {
    unsafe {
        let mut t: pthread_t = 0;
        pthread_create(&mut t, null(), from_waiter, null_mut());
        // Until the waiter is moved: wake 0, requeue 1, expecting FROM == 0.
        let (from, to) = (&raw mut FROM, &raw mut TO);
        let op = FUTEX_CMP_REQUEUE | FUTEX_PRIVATE_FLAG;
        while syscall(SYS_FUTEX, from, op, 0, 1usize, to, 0) < 1 {
            usleep(1000);
        }
        let woken = syscall(SYS_FUTEX, to, FUTEX_WAKE | FUTEX_PRIVATE_FLAG, 1);
        pthread_join(t, null_mut());
        printf(c"futex requeue of 0: then woken at the target: %ld\n".as_ptr(), woken);
    }
}

// --- futex: FUTEX_WAIT_BITSET with an absolute CLOCK_MONOTONIC deadline ---
unsafe fn futex_bitset() {
    unsafe {
        let mut word: c_int = 0;
        let mut dl = ts_zero();
        clock_gettime(CLOCK_MONOTONIC, &mut dl);
        let start = now_ms();
        dl.tv_nsec += 20 * 1000000;
        if dl.tv_nsec >= 1000000000 {
            dl.tv_sec += 1;
            dl.tv_nsec -= 1000000000;
        }
        let mut r = syscall(
            SYS_FUTEX,
            &raw mut word,
            FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG,
            0,
            &raw const dl,
            0,
            FUTEX_BITSET_MATCH_ANY,
        );
        let waited = now_ms() - start;
        printf(
            c"futex wait_bitset timeout: %s, waited >= 20ms: %s, < 1s: %s\n".as_ptr(),
            res(r),
            yes_no(waited >= 20),
            yes_no(waited < 1000),
        );
        r = syscall(
            SYS_FUTEX,
            &raw mut word,
            FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG,
            1,
            &raw const dl,
            0,
            FUTEX_BITSET_MATCH_ANY,
        );
        printf(c"futex wait_bitset value mismatch: %s\n".as_ptr(), res(r));
    }
}

// --- epoll ---
static mut EFD_NOISE: c_int = 0;

unsafe extern "C" fn noise(_arg: *mut c_void) -> *mut c_void {
    unsafe {
        for _ in 0..60 {
            let one: u64 = 1;
            write(*&raw const EFD_NOISE, (&raw const one).cast(), 8);
            usleep(5000);
        }
        null_mut()
    }
}

fn event(events: u32) -> epoll_event {
    epoll_event { events, data: 0 }
}

unsafe fn epoll_checks() {
    unsafe {
        let ep = epoll_create1(0);
        let f = open(c"epollfile".as_ptr(), O_RDWR | O_CREAT | O_TRUNC, 0o644);
        let mut ev = event(EPOLLIN);
        let r = epoll_ctl(ep, EPOLL_CTL_ADD, f, &mut ev) as c_long;
        printf(c"epoll_ctl on a regular file: %s\n".as_ptr(), res(r));
        close(f);

        // Writes to an eventfd the epoll set doesn't watch must not extend the timeout.
        let watched = eventfd(0, EFD_NONBLOCK);
        *&raw mut EFD_NOISE = eventfd(0, EFD_NONBLOCK);
        epoll_ctl(ep, EPOLL_CTL_ADD, watched, &mut ev);
        let mut t: pthread_t = 0;
        pthread_create(&mut t, null(), noise, null_mut());
        usleep(1000);
        let start = now_ms();
        let mut out = event(0);
        let n = epoll_wait(ep, &mut out, 1, 50);
        let waited = now_ms() - start;
        printf(
            c"epoll_wait 50ms with unrelated eventfd writes: %d events, waited >= 50ms: %s, < 200ms: %s\n"
                .as_ptr(),
            n,
            yes_no(waited >= 50),
            yes_no(waited < 200),
        );
        pthread_join(t, null_mut());

        // Edge-triggered: reported once per change, not while it stays ready.
        let et = eventfd(0, EFD_NONBLOCK);
        let ep2 = epoll_create1(0);
        let mut eev = event(EPOLLIN | EPOLLET);
        epoll_ctl(ep2, EPOLL_CTL_ADD, et, &mut eev);
        let one: u64 = 1;
        write(et, (&raw const one).cast(), 8);
        let mut a = epoll_wait(ep2, &mut out, 1, 0);
        let mut b = epoll_wait(ep2, &mut out, 1, 0);
        write(et, (&raw const one).cast(), 8);
        let mut c = epoll_wait(ep2, &mut out, 1, 0);
        printf(
            c"EPOLLET eventfd: after a write %d, again %d, after another write %d\n".as_ptr(),
            a,
            b,
            c,
        );
        // One-shot: reported once, then off until EPOLL_CTL_MOD.
        let mut oev = event(EPOLLIN | EPOLLONESHOT);
        epoll_ctl(ep2, EPOLL_CTL_DEL, et, null_mut());
        epoll_ctl(ep2, EPOLL_CTL_ADD, et, &mut oev);
        a = epoll_wait(ep2, &mut out, 1, 0);
        write(et, (&raw const one).cast(), 8);
        b = epoll_wait(ep2, &mut out, 1, 0);
        epoll_ctl(ep2, EPOLL_CTL_MOD, et, &mut oev);
        c = epoll_wait(ep2, &mut out, 1, 0);
        printf(
            c"EPOLLONESHOT eventfd: first %d, after a write %d, after EPOLL_CTL_MOD %d\n".as_ptr(),
            a,
            b,
            c,
        );
        // A closed watched fd's number, reused by a new file: the old watch
        // is gone (Linux drops it with its file), so the new one can be added.
        close(et);
        let reused = eventfd(1, EFD_NONBLOCK);
        let mut stale = event(EPOLLIN);
        stale.data = 7;
        let added = epoll_ctl(ep2, EPOLL_CTL_ADD, reused, &mut stale) as c_long;
        out = event(0);
        let n = epoll_wait(ep2, &mut out, 1, 0);
        let data = out.data;
        printf(
            c"epoll fd number reused (same number: %s): add %s, %d events with data %d\n"
                .as_ptr(),
            yes_no(reused == et),
            res(added),
            n,
            data as c_int,
        );
        close(reused);
        close(ep2);
    }
}

// --- memory ---
unsafe fn mem_checks() {
    unsafe {
        let page: usize = 4096;
        let p = mmap(
            null_mut(),
            page,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        ) as *mut u8;
        *p = b'x';
        let q = mmap(
            p.cast(),
            page,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE,
            -1,
            0,
        );
        printf(
            c"mmap MAP_FIXED_NOREPLACE over a mapping: %s, old byte kept: %s\n".as_ptr(),
            if q == MAP_FAILED {
                err(errno())
            } else {
                c"ok".as_ptr()
            },
            yes_no(*p == b'x'),
        );

        let cur = syscall(SYS_BRK, 0usize) as usize;
        let base = (cur + page - 1) & !(page - 1);
        let top = base + 3 * page;
        syscall(SYS_BRK, top);
        memset(base as *mut c_void, 0xaa, 3 * page);
        syscall(SYS_BRK, base);
        syscall(SYS_BRK, top);
        let mut zero = true;
        let mut c = base as *const u8;
        while c < top as *const u8 {
            if *c != 0 {
                zero = false;
            }
            c = c.add(1);
        }
        printf(
            c"brk shrink then grow: new pages zeroed: %s\n".as_ptr(),
            yes_no(zero),
        );
    }
}

// --- read/write ---
unsafe fn io_checks() {
    unsafe {
        let mut buf = [0 as c_char; 64];
        let bufp = buf.as_mut_ptr();
        let mut f = open(c"io.txt".as_ptr(), O_RDWR | O_CREAT | O_TRUNC, 0o644);
        let iov = [
            iovec {
                iov_base: c"hello".as_ptr() as *mut c_void,
                iov_len: 5,
            },
            iovec {
                iov_base: 8 as *mut c_void,
                iov_len: 5,
            },
        ];
        let mut r = writev(f, iov.as_ptr(), 2) as c_long;
        slurp(c"io.txt".as_ptr(), bufp, buf.len());
        printf(
            c"writev with a bad second buffer: returned %ld (%s), file \"%s\"\n".as_ptr(),
            r,
            if r < 0 { err(errno()) } else { c"ok".as_ptr() },
            bufp,
        );

        let mut a = [0 as c_char; 3];
        let riov = [
            iovec {
                iov_base: a.as_mut_ptr().cast(),
                iov_len: 3,
            },
            iovec {
                iov_base: 8 as *mut c_void,
                iov_len: 5,
            },
        ];
        lseek(f, 0, SEEK_SET);
        r = readv(f, riov.as_ptr(), 2) as c_long;
        printf(
            c"readv with a bad second buffer: returned %ld (%s)\n".as_ptr(),
            r,
            if r < 0 { err(errno()) } else { c"ok".as_ptr() },
        );

        printf(
            c"pread negative offset: %s\n".as_ptr(),
            res(pread(f, bufp.cast(), 1, -1) as c_long),
        );
        printf(
            c"pwrite negative offset: %s\n".as_ptr(),
            res(pwrite(f, c"z".as_ptr().cast(), 1, -1) as c_long),
        );
        printf(
            c"read bad fd and bad buffer: %s\n".as_ptr(),
            res(read(-1, 8 as *mut c_void, 5) as c_long),
        );
        printf(
            c"write bad fd and bad buffer: %s\n".as_ptr(),
            res(write(-1, 8 as *const c_void, 5) as c_long),
        );
        close(f);

        f = open(c"append.txt".as_ptr(), O_RDWR | O_CREAT | O_TRUNC, 0o644);
        write(f, c"abc".as_ptr().cast(), 3);
        lseek(f, 0, SEEK_SET);
        r = fcntl(f, F_SETFL, O_APPEND) as c_long;
        write(f, c"de".as_ptr().cast(), 2);
        let fl = fcntl(f, F_GETFL);
        slurp(c"append.txt".as_ptr(), bufp, buf.len());
        printf(
            c"F_SETFL O_APPEND: %s, F_GETFL has O_APPEND: %s, file \"%s\"\n".as_ptr(),
            res(r),
            yes_no(fl & O_APPEND != 0),
            bufp,
        );
        pwrite(f, c"XY".as_ptr().cast(), 2, 0);
        slurp(c"append.txt".as_ptr(), bufp, buf.len());
        printf(
            c"pwrite at 0 on an O_APPEND fd: file \"%s\"\n".as_ptr(),
            bufp,
        );
        close(f);
    }
}

// --- paths and stat ---
static mut LONGPATH: [c_char; 5000] = [0; 5000];
static mut LONGNAME: [c_char; 302] = [0; 302];
static mut DEEP: [c_char; 1024] = [0; 1024];

unsafe fn path_checks() {
    unsafe {
        let mut f = open(c"plain.txt".as_ptr(), O_WRONLY | O_CREAT | O_TRUNC, 0o644);
        close(f);
        printf(
            c"open existing file with trailing slash: %s\n".as_ptr(),
            res(open(c"plain.txt/".as_ptr(), O_RDONLY) as c_long),
        );
        printf(
            c"create with trailing slash: %s\n".as_ptr(),
            res(open(c"fresh/".as_ptr(), O_WRONLY | O_CREAT, 0o644) as c_long),
        );
        printf(c"stat with trailing slash: ".as_ptr());
        let mut st: stat = core::mem::zeroed();
        let stp = &raw mut st;
        printf(
            c"%s\n".as_ptr(),
            res(stat(c"plain.txt/".as_ptr(), stp) as c_long),
        );

        let longpath = (&raw mut LONGPATH).cast::<c_char>();
        *longpath = b'a' as c_char;
        memset(longpath.add(1).cast(), b'a' as c_int, 5000 - 2);
        printf(
            c"open 5000-byte path: %s\n".as_ptr(),
            res(open(longpath, O_RDONLY) as c_long),
        );
        let longname = (&raw mut LONGNAME).cast::<c_char>();
        *longname = b'b' as c_char;
        memset(longname.add(1).cast(), b'b' as c_int, 300);
        printf(
            c"open 300-byte name: %s\n".as_ptr(),
            res(open(longname, O_WRONLY | O_CREAT, 0o644) as c_long),
        );
        // Paths longer than 255 bytes whose names are each at most 255.
        let deep = (&raw mut DEEP).cast::<c_char>();
        let mut seg = [0 as c_char; 256];
        let segp = seg.as_mut_ptr();
        memset(segp.cast(), b'c' as c_int, 200);
        *segp.add(200) = 0;
        strcpy(deep, segp);
        for _ in 0..3 {
            mkdir(deep, 0o755);
            strcat(deep, c"/".as_ptr());
            strcat(deep, segp);
        }
        printf(
            c"mkdir at %zu bytes: %s\n".as_ptr(),
            strlen(deep),
            res(mkdir(deep, 0o755) as c_long),
        );
        strcat(deep, c"/f.txt".as_ptr());
        f = open(deep, O_WRONLY | O_CREAT | O_TRUNC, 0o644);
        printf(
            c"create at %zu bytes: %s\n".as_ptr(),
            strlen(deep),
            res(f as c_long),
        );
        write(f, c"deep\n".as_ptr().cast(), 5);
        close(f);
        let mut back = [0 as c_char; 8];
        f = open(deep, O_RDONLY);
        read(f, back.as_mut_ptr().cast(), back.len() - 1);
        close(f);
        printf(c"read back: %s".as_ptr(), back.as_ptr());
        printf(
            c"stat: %s, size %ld\n".as_ptr(),
            res(stat(deep, stp) as c_long),
            (*stp).st_size as c_long,
        );
        memset(segp.cast(), b'd' as c_int, 255);
        *segp.add(255) = 0;
        f = open(segp, O_WRONLY | O_CREAT, 0o644);
        printf(c"create 255-byte name: %s\n".as_ptr(), res(f as c_long));
        close(f);

        f = open(c"gone.txt".as_ptr(), O_RDWR | O_CREAT | O_TRUNC, 0o644);
        fstat(f, stp);
        let before = (*stp).st_nlink as c_int;
        unlink(c"gone.txt".as_ptr());
        fstat(f, stp);
        printf(
            c"st_nlink before/after unlink while open: %d/%d\n".as_ptr(),
            before,
            (*stp).st_nlink as c_int,
        );
        close(f);
    }
}

// --- directories ---
unsafe extern "C" fn cmp_str(a: *const c_void, b: *const c_void) -> c_int {
    unsafe { strcmp(*(a as *const *const c_char), *(b as *const *const c_char)) }
}

static mut NAMES: [[c_char; 32]; 16] = [[0; 32]; 16];

/// Names in the directory, sorted (Linux lists in hash order), dirs with '/'.
unsafe fn list_dir(label: *const c_char, d: *mut DIR) {
    unsafe {
        let names = (&raw mut NAMES).cast::<[c_char; 32]>();
        let mut sorted: [*mut c_char; 16] = [null_mut(); 16];
        let mut n = 0;
        loop {
            let e = readdir(d);
            if e.is_null() || n >= 16 {
                break;
            }
            let name = names.add(n).cast::<c_char>();
            snprintf(
                name,
                32,
                c"%s%s".as_ptr(),
                (&raw const (*e).d_name).cast::<c_char>(),
                if (*e).d_type == DT_DIR {
                    c"/".as_ptr()
                } else {
                    c"".as_ptr()
                },
            );
            sorted[n] = name;
            n += 1;
        }
        qsort(
            sorted.as_mut_ptr().cast(),
            n,
            size_of::<*mut c_char>(),
            cmp_str,
        );
        printf(c"%s:".as_ptr(), label);
        for name in &sorted[..n] {
            printf(c" %s".as_ptr(), *name);
        }
        printf(c"\n".as_ptr());
    }
}

unsafe fn dir_checks() {
    unsafe {
        let mut st: stat = core::mem::zeroed();
        let stp = &raw mut st;
        let mut first = res(mkdir(c"d".as_ptr(), 0o755) as c_long);
        printf(
            c"mkdir: %s, again: %s\n".as_ptr(),
            first,
            res(mkdir(c"d".as_ptr(), 0o755) as c_long),
        );
        close(open(c"d/f1".as_ptr(), O_WRONLY | O_CREAT, 0o644));
        printf(
            c"mkdir d/sub: %s\n".as_ptr(),
            res(mkdir(c"d/sub".as_ptr(), 0o755) as c_long),
        );
        let mut r = stat(c"d".as_ptr(), stp);
        printf(
            c"stat dir: %s, S_ISDIR: %s; with trailing slash: %s\n".as_ptr(),
            res(r as c_long),
            yes_no(s_isdir((*stp).st_mode)),
            res(stat(c"d/".as_ptr(), stp) as c_long),
        );
        r = stat(c".".as_ptr(), stp);
        printf(
            c"stat .: %s, S_ISDIR: %s\n".as_ptr(),
            res(r as c_long),
            yes_no(s_isdir((*stp).st_mode)),
        );
        printf(
            c"stat through a file (d/f1/x): %s\n".as_ptr(),
            res(stat(c"d/f1/x".as_ptr(), stp) as c_long),
        );
        printf(
            c"open dir for writing: %s\n".as_ptr(),
            res(open(c"d".as_ptr(), O_WRONLY) as c_long),
        );
        printf(
            c"open file with O_DIRECTORY: %s\n".as_ptr(),
            res(open(c"d/f1".as_ptr(), O_RDONLY | O_DIRECTORY) as c_long),
        );
        let fd = open(c"d".as_ptr(), O_RDONLY);
        let mut c: c_char = 0;
        printf(
            c"read a dir fd: %s\n".as_ptr(),
            res(read(fd, (&raw mut c).cast(), 1) as c_long),
        );
        let mut small = [0 as c_char; 10];
        printf(
            c"getdents64 into 10 bytes: %s\n".as_ptr(),
            res(syscall(SYS_GETDENTS64, fd, small.as_mut_ptr(), small.len())),
        );
        close(fd);

        let d = opendir(c"d".as_ptr());
        list_dir(c"list d".as_ptr(), d);
        rewinddir(d);
        list_dir(c"list d after rewinddir".as_ptr(), d);
        closedir(d);

        printf(
            c"rmdir non-empty: %s\n".as_ptr(),
            res(rmdir(c"d".as_ptr()) as c_long),
        );
        printf(
            c"unlink a dir: %s\n".as_ptr(),
            res(unlink(c"d/sub".as_ptr()) as c_long),
        );
        printf(
            c"rmdir a file: %s\n".as_ptr(),
            res(rmdir(c"d/f1".as_ptr()) as c_long),
        );
        unlink(c"d/f1".as_ptr());
        first = res(rmdir(c"d/sub".as_ptr()) as c_long);
        printf(
            c"rmdir d/sub: %s, rmdir d: %s\n".as_ptr(),
            first,
            res(rmdir(c"d".as_ptr()) as c_long),
        );
        printf(
            c"stat removed dir: %s\n".as_ptr(),
            res(stat(c"d".as_ptr(), stp) as c_long),
        );
    }
}

// --- descriptors: dup, dup3, F_DUPFD, close-on-exec ---
unsafe fn fd_checks() {
    unsafe {
        let mut buf = [0 as c_char; 16];
        let mut s = [0 as c_char; 16];
        let mut t = [0 as c_char; 16];
        let a = open(c"dup.txt".as_ptr(), O_RDWR | O_CREAT | O_TRUNC, 0o644);
        let b = dup(a);
        write(a, c"abc".as_ptr().cast(), 3);
        printf(
            c"dup shares the offset: %s\n".as_ptr(),
            yes_no(lseek(b, 0, SEEK_CUR) == 3),
        );
        printf(
            c"dup is the lowest free fd: %s\n".as_ptr(),
            yes_no(b == a + 1),
        );
        printf(c"F_GETFD after dup: %d\n".as_ptr(), fcntl(b, F_GETFD));
        close(a);
        lseek(b, 0, SEEK_SET);
        let n = read(b, buf.as_mut_ptr().cast(), buf.len() - 1);
        printf(
            c"read through the dup after closing the original: \"%.*s\"\n".as_ptr(),
            (if n < 0 { 0 } else { n }) as c_int,
            buf.as_ptr(),
        );

        printf(
            c"dup3 to itself: %s\n".as_ptr(),
            res(dup3(b, b, 0) as c_long),
        );
        printf(
            c"dup3 with bad flags: %s\n".as_ptr(),
            res(dup3(b, 100, O_APPEND) as c_long),
        );
        printf(
            c"dup3 from a bad fd: %s\n".as_ptr(),
            res(dup3(-1, 100, 0) as c_long),
        );
        let c = dup3(b, 100, O_CLOEXEC);
        printf(
            c"dup3 to 100 with O_CLOEXEC: %d, F_GETFD %d\n".as_ptr(),
            c,
            fcntl(100, F_GETFD),
        );
        let other = open(c"other.txt".as_ptr(), O_RDWR | O_CREAT | O_TRUNC, 0o644);
        dup3(b, other, 0); // closes other.txt silently
        write(other, c"XY".as_ptr().cast(), 2);
        slurp(c"dup.txt".as_ptr(), s.as_mut_ptr(), s.len());
        slurp(c"other.txt".as_ptr(), t.as_mut_ptr(), t.len());
        printf(
            c"dup3 onto an open fd: dup.txt \"%s\", other.txt \"%s\"\n".as_ptr(),
            s.as_ptr(),
            t.as_ptr(),
        );
        printf(
            c"dup2 to itself: %s\n".as_ptr(),
            if dup2(b, b) == b {
                c"ok".as_ptr()
            } else {
                err(errno())
            },
        );
        let d = fcntl(b, F_DUPFD, 50);
        printf(
            c"F_DUPFD from 50: %d, F_GETFD %d\n".as_ptr(),
            d,
            fcntl(d, F_GETFD),
        );
        let e = fcntl(b, F_DUPFD_CLOEXEC, 50);
        printf(
            c"F_DUPFD_CLOEXEC from 50: %d, F_GETFD %d\n".as_ptr(),
            e,
            fcntl(e, F_GETFD),
        );
        let g = open(c"dup.txt".as_ptr(), O_RDONLY | O_CLOEXEC);
        let h = open(c"dup.txt".as_ptr(), O_RDONLY);
        printf(
            c"F_GETFD after open with and without O_CLOEXEC: %d %d\n".as_ptr(),
            fcntl(g, F_GETFD),
            fcntl(h, F_GETFD),
        );
        let r = ioctl(h, FIOCLEX);
        printf(
            c"ioctl FIOCLEX: %s, F_GETFD %d\n".as_ptr(),
            res(r as c_long),
            fcntl(h, F_GETFD),
        );
        let r = ioctl(h, FIONCLEX);
        printf(
            c"ioctl FIONCLEX: %s, F_GETFD %d\n".as_ptr(),
            res(r as c_long),
            fcntl(h, F_GETFD),
        );
        let mut termios = [0u8; 64];
        printf(
            c"ioctl TCGETS on a file: %s\n".as_ptr(),
            res(ioctl(h, TCGETS, termios.as_mut_ptr()) as c_long),
        );
        printf(
            c"close: %s, again: %s\n".as_ptr(),
            res(close(c) as c_long),
            res(close(c) as c_long),
        );
        fflush(stdout);
        let out = dup(1);
        write(out, c"written through dup(1)\n".as_ptr().cast(), 23);
        close(out);
        close(b);
        close(other);
        close(d);
        close(e);
        close(g);
        close(h);
    }
}

/// Found comparing again (2026-11-23).
unsafe fn more_checks() {
    unsafe {
        printf(
            c"dup3(bad, bad): %s\n".as_ptr(),
            res(dup3(77, 77, 0) as c_long),
        );
        let ep = epoll_create1(0);
        let mut ev = event(EPOLLIN);
        printf(
            c"epoll watching itself: %s\n".as_ptr(),
            res(epoll_ctl(ep, EPOLL_CTL_ADD, ep, &mut ev) as c_long),
        );
        close(ep);
        printf(
            c"rename /: %s\n".as_ptr(),
            res(rename(c"/".as_ptr(), c"elsewhere".as_ptr()) as c_long),
        );

        // brk (raw: musl's sbrk only reports the break): shrinking and
        // growing again gives zeroed whole pages.
        let top = syscall(SYS_BRK, 0usize) as *mut u8;
        let end = top.wrapping_add(3 * 4096);
        let grew = syscall(SYS_BRK, end) as *mut u8 == end;
        memset(top.cast(), 0x5a, end as usize - top as usize);
        syscall(SYS_BRK, top);
        syscall(SYS_BRK, end);
        let page = ((top as usize + 4095) & !4095usize) as *const u8;
        let mut zero = true;
        let mut c = page;
        while c < end {
            zero &= *c == 0;
            c = c.add(1);
        }
        printf(
            c"brk grown: %s, shrunk and grown again: whole pages zeroed: %s\n".as_ptr(),
            yes_no(grew),
            yes_no(zero),
        );
        syscall(SYS_BRK, top);
    }
}

static mut EFD_BLOCKING: c_int = 0;

unsafe extern "C" fn poke_later(_arg: *mut c_void) -> *mut c_void {
    unsafe {
        usleep(10000);
        let v: u64 = 5;
        write(*&raw const EFD_BLOCKING, (&raw const v).cast(), 8);
        null_mut()
    }
}

/// The descriptor layer: access modes, offsets, flags shared by dup, blocking.
unsafe fn open_file_checks() {
    unsafe {
        signal(SIGPIPE, SIG_IGN); // Linux would end the program at the EPIPE below
        let mut p = [0 as c_int; 2];
        pipe2(p.as_mut_ptr(), 0);
        printf(
            c"lseek on a pipe: %s, pread: %s\n".as_ptr(),
            res(lseek(p[0], 0, SEEK_SET) as c_long),
            res(pread(p[0], byte().as_mut_ptr().cast(), 1, 0) as c_long),
        );
        printf(
            c"write to a pipe's read end: %s, read from its write end: %s\n".as_ptr(),
            res(write(p[0], c"x".as_ptr().cast(), 1) as c_long),
            res(read(p[1], byte().as_mut_ptr().cast(), 1) as c_long),
        );
        let d = dup(p[0]);
        fcntl(d, F_SETFL, O_NONBLOCK);
        printf(
            c"O_NONBLOCK set through a dup: read %s\n".as_ptr(),
            res(read(p[0], byte().as_mut_ptr().cast(), 1) as c_long),
        );
        close(d);

        let ep = epoll_create1(0);
        let mut ev = event(EPOLLIN | EPOLLOUT);
        let mut out = event(0);
        epoll_ctl(ep, EPOLL_CTL_ADD, p[0], &mut ev);
        close(p[1]);
        let mut n = epoll_wait(ep, &mut out, 1, 0);
        printf(
            c"pipe read end, writer closed: %d event(s) %#x\n".as_ptr(),
            n,
            if n > 0 { out.events } else { 0 },
        );
        close(p[0]);
        pipe2(p.as_mut_ptr(), 0);
        epoll_ctl(ep, EPOLL_CTL_ADD, p[1], &mut ev);
        close(p[0]);
        n = epoll_wait(ep, &mut out, 1, 0);
        printf(
            c"pipe write end, reader closed: %d event(s) %#x\n".as_ptr(),
            n,
            if n > 0 { out.events } else { 0 },
        );
        printf(
            c"zero-length write without a reader: %s, one byte: %s\n".as_ptr(),
            res(write(p[1], c"".as_ptr().cast(), 0) as c_long),
            res(write(p[1], c"x".as_ptr().cast(), 1) as c_long),
        );
        close(p[1]);
        close(ep);

        let f = open(c"flags.txt".as_ptr(), O_RDWR | O_CREAT | O_TRUNC, 0o644);
        write(f, c"abc".as_ptr().cast(), 3);
        lseek(f, 0, SEEK_SET);
        fcntl(f, F_SETFL, O_APPEND | O_NONBLOCK);
        let fl = fcntl(f, F_GETFL);
        write(f, c"X".as_ptr().cast(), 1);
        printf(
            c"F_SETFL O_APPEND|O_NONBLOCK on a file: rdwr %s append %s nonblock %s; write lands at the end, offset %ld\n"
                .as_ptr(),
            yes_no(fl & O_ACCMODE == O_RDWR),
            yes_no(fl & O_APPEND != 0),
            yes_no(fl & O_NONBLOCK != 0),
            lseek(f, 0, SEEK_CUR) as c_long,
        );
        close(f);
        let r = open(c"flags.txt".as_ptr(), O_RDONLY);
        let w = open(c"flags.txt".as_ptr(), O_WRONLY);
        printf(
            c"write to O_RDONLY: %s, read from O_WRONLY: %s, ftruncate O_RDONLY: %s\n".as_ptr(),
            res(write(r, c"x".as_ptr().cast(), 1) as c_long),
            res(read(w, byte().as_mut_ptr().cast(), 1) as c_long),
            res(ftruncate(r, 0) as c_long),
        );
        close(r);
        close(w);

        *&raw mut EFD_BLOCKING = eventfd(0, 0);
        let mut t: pthread_t = 0;
        pthread_create(&mut t, null(), poke_later, null_mut());
        let mut v: u64 = 0;
        let got = read(*&raw const EFD_BLOCKING, (&raw mut v).cast(), 8) as c_long;
        printf(
            c"blocking eventfd read: %ld bytes, value %llu\n".as_ptr(),
            got,
            v,
        );
        pthread_join(t, null_mut());
        close(*&raw const EFD_BLOCKING);
    }
}

// clock_nanosleep returns the error (not -1 and errno). A negative time
// is EINVAL also when it's absolute (it's before boot, not far ahead).
unsafe fn time_checks() {
    unsafe {
        let neg_sec = timespec {
            tv_sec: -1,
            tv_nsec: 0,
        };
        let neg_nsec = timespec {
            tv_sec: 0,
            tv_nsec: -1,
        };
        printf(
            c"clock_nanosleep TIMER_ABSTIME, negative seconds: %s, negative nanoseconds: %s\n"
                .as_ptr(),
            err(clock_nanosleep(
                CLOCK_MONOTONIC,
                TIMER_ABSTIME,
                &neg_sec,
                null_mut(),
            )),
            err(clock_nanosleep(
                CLOCK_MONOTONIC,
                TIMER_ABSTIME,
                &neg_nsec,
                null_mut(),
            )),
        );
    }
}

// --- vDSO: libc's clock_gettime there agrees with the syscall ---
fn ts_ns(t: timespec) -> i64 {
    t.tv_sec * 1000000000 + t.tv_nsec
}

unsafe fn vdso_checks() {
    unsafe {
        let mut a = ts_zero();
        let mut b = ts_zero();
        let mut c = ts_zero();
        let mut ra = ts_zero();
        let mut rb = ts_zero();
        clock_gettime(CLOCK_MONOTONIC, &mut a);
        syscall(SYS_CLOCK_GETTIME, CLOCK_MONOTONIC, &raw mut b);
        clock_gettime(CLOCK_MONOTONIC, &mut c);
        clock_getres(CLOCK_MONOTONIC, &mut ra);
        syscall(SYS_CLOCK_GETRES, CLOCK_MONOTONIC, &raw mut rb);
        printf(
            c"vdso: %s; CLOCK_MONOTONIC from it and the syscall in order: %s; same resolution: %s\n"
                .as_ptr(),
            if getauxval(AT_SYSINFO_EHDR) != 0 {
                c"mapped".as_ptr()
            } else {
                c"none".as_ptr()
            },
            yes_no(ts_ns(a) <= ts_ns(b) && ts_ns(b) <= ts_ns(c)),
            yes_no(ts_ns(ra) == ts_ns(rb)),
        );
    }
}

/// Many separate mappings (a page apart, so none merge): each is made, or
/// fails with ENOMEM at the kernel's limit (Linux's map count), and the
/// process goes on. Last: the mappings stay.
unsafe fn many_mappings() {
    unsafe {
        let page: usize = 4096;
        let mut base = mmap(
            null_mut(),
            page,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        ) as *mut u8;
        base = base.wrapping_add(1 << 30); // past where the program's own mappings grow
        let mut ok = true;
        let mut failed = false;
        for i in 0..200 {
            let want = base.wrapping_add(2 * i * page);
            let p = mmap(
                want.cast(),
                page,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE,
                -1,
                0,
            );
            if p == MAP_FAILED {
                if errno() != ENOMEM {
                    ok = false;
                }
                failed = true;
            } else {
                if failed || p.cast::<u8>() != want {
                    ok = false; // none made after a failure
                }
                *p.cast::<u8>() = 1;
            }
        }
        printf(
            c"200 separate mappings: each made, or ENOMEM from then on: %s\n".as_ptr(),
            yes_no(ok),
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        cond_broadcast();
        futex_bitset();
        futex_requeue_none();
        epoll_checks();
        mem_checks();
        io_checks();
        path_checks();
        dir_checks();
        fd_checks();
        more_checks();
        open_file_checks();
        time_checks();
        vdso_checks();
        many_mappings();
        0
    }
}
