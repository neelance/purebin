//! A tool whose executions continue a snapshot (`Tool::start`): its
//! startup reads /in/config and starts a helper thread that waits in
//! epoll_wait on an eventfd; then the main thread reads its run's entry
//! from descriptor 3 (the snapshot point), hands it to the helper through
//! the eventfd, and the helper writes /out/<entry> with a byte the startup
//! wrote to a pipe. A second helper computes meanwhile, spinning until the
//! main thread has its entry: at the snapshot point it runs on another core,
//! so taking the snapshot waits for it to leave that core. A third reads
//! /late/f, whose bytes come long after the snapshot point: taking the
//! snapshot waits for them too. With config `x` it exits with 3 before
//! reading descriptor 3; with `o`, it keeps /in/config open, a descriptor a
//! snapshot can't copy. An entry starting with `+` is a nested startup's
//! (a `start` below another): kept as the prefix, and descriptor 3 is read
//! again for the run's entry. Before the snapshot point it writes
//! /out/log (`startup config ...`, and the prefix's line), and each run
//! appends its own line: the startup's writes, continued by each clone.
//! With config `w` it exits with 0 right after writing the log; with `k`
//! it crashes (a write to address 8) before descriptor 3.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_uint, c_ulong, c_void};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicI32, Ordering};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

/// musl's `FILE`, opaque.
#[repr(C)]
struct FILE {
    _private: [u8; 0],
}

/// `struct epoll_event`: not packed on aarch64 (only on x86_64), so the
/// data is at offset 8.
#[repr(C)]
struct epoll_event {
    events: u32,
    data: u64,
}

#[allow(non_camel_case_types)]
type pthread_t = c_ulong;

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn snprintf(s: *mut c_char, n: usize, format: *const c_char, ...) -> c_int;
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE;
    fn fprintf(f: *mut FILE, format: *const c_char, ...) -> c_int;
    fn fclose(f: *mut FILE) -> c_int;
    fn fputs(s: *const c_char, f: *mut FILE) -> c_int;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn mkdir(path: *const c_char, mode: c_uint) -> c_int;
    fn pipe(fds: *mut c_int) -> c_int;
    fn usleep(us: c_uint) -> c_int;
    fn eventfd(initval: c_uint, flags: c_int) -> c_int;
    fn epoll_create1(flags: c_int) -> c_int;
    fn epoll_ctl(ep: c_int, op: c_int, fd: c_int, ev: *mut epoll_event) -> c_int;
    fn epoll_wait(ep: c_int, evs: *mut epoll_event, n: c_int, timeout: c_int) -> c_int;
    fn pthread_create(
        t: *mut pthread_t,
        attr: *const c_void,
        start: extern "C" fn(*mut c_void) -> *mut c_void,
        arg: *mut c_void,
    ) -> c_int;
    fn pthread_join(t: pthread_t, ret: *mut *mut c_void) -> c_int;
}

const O_RDONLY: c_int = 0;
const EPOLLIN: u32 = 1;
const EPOLL_CTL_ADD: c_int = 1;

static mut EFD: c_int = 0;
static mut EP: c_int = 0;
static mut PIPEFD: [c_int; 2] = [0; 2];
static mut CONFIG: [c_char; 16] = [0; 16];
static mut ENTRY: [c_char; 64] = [0; 64];
static mut PREFIX: [c_char; 64] = [0; 64];
static GO: AtomicI32 = AtomicI32::new(0);
static STOPPED: AtomicI32 = AtomicI32::new(0);
/// The late file's bytes, once read: 0 before.
static LATE: AtomicI32 = AtomicI32::new(0);
/// What `LATE` was when the main thread had its entry.
static LATE_AT_ENTRY: AtomicI32 = AtomicI32::new(0);

extern "C" fn late_reader(_arg: *mut c_void) -> *mut c_void {
    unsafe {
        let fd = open(c"/late/f".as_ptr(), O_RDONLY);
        let mut b = 0u8;
        if fd >= 0 && read(fd, (&raw mut b).cast(), 1) == 1 {
            LATE.store(i32::from(b), Ordering::Release);
        }
        close(fd); // an open file can't be copied into a clone
        null_mut()
    }
}

extern "C" fn spinner(_arg: *mut c_void) -> *mut c_void {
    while GO.load(Ordering::Acquire) == 0 {}
    STOPPED.store(1, Ordering::Release);
    null_mut()
}

extern "C" fn helper(_arg: *mut c_void) -> *mut c_void {
    unsafe {
        let mut ev = epoll_event { events: 0, data: 0 };
        while epoll_wait(EP, &mut ev, 1, -1) != 1 {}
        let mut n: u64 = 0;
        read(EFD, (&raw mut n).cast(), size_of::<u64>());
        let mut byte = b'?' as c_char;
        read(PIPEFD[0], (&raw mut byte).cast(), 1);
        mkdir(c"/out".as_ptr(), 0o755);
        let mut path = [0 as c_char; 96];
        let entry = (&raw const ENTRY).cast::<c_char>();
        snprintf(path.as_mut_ptr(), path.len(), c"/out/%s".as_ptr(), entry);
        let log = fopen(c"/out/log".as_ptr(), c"a".as_ptr());
        fprintf(log, c"run %s\n".as_ptr(), entry);
        fclose(log);
        let f = fopen(path.as_ptr(), c"w".as_ptr());
        fprintf(
            f,
            c"%s%s: config %s, from the helper thread, pipe %c, spinner %s, late file %c\n"
                .as_ptr(),
            entry,
            (&raw const PREFIX).cast::<c_char>(),
            (&raw const CONFIG).cast::<c_char>(),
            c_int::from(byte),
            if STOPPED.load(Ordering::Acquire) != 0 {
                c"stopped".as_ptr()
            } else {
                c"still spinning".as_ptr()
            },
            match LATE_AT_ENTRY.load(Ordering::Acquire) {
                0 => c_int::from(b'-'),
                b => b,
            },
        );
        fclose(f);
        null_mut()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let config = (&raw mut CONFIG).cast::<c_char>();
        let entry = (&raw mut ENTRY).cast::<c_char>();
        let fd = open(c"/in/config".as_ptr(), O_RDONLY);
        let mut n = read(fd, config.cast(), 16 - 1);
        if n != 1 || *config != b'o' as c_char {
            close(fd); // with config `o`, still open at descriptor 3
        }
        *config.add(if n > 0 { n as usize } else { 0 }) = 0;
        if *config == b'x' as c_char {
            return 3; // before descriptor 3: every run ends so
        }
        // Written before the snapshot point, closed: each clone has it.
        mkdir(c"/out".as_ptr(), 0o755);
        let log = fopen(c"/out/log".as_ptr(), c"w".as_ptr());
        fprintf(log, c"startup config %s\n".as_ptr(), config);
        fclose(log);
        if *config == b'w' as c_char {
            return 0; // every run ends so, its output this log
        }
        if *config == b'k' as c_char {
            (8 as *mut u8).write_volatile(1); // a crash: the startup is aborted
        }
        EFD = eventfd(0, 0);
        EP = epoll_create1(0);
        let mut ev = epoll_event {
            events: EPOLLIN,
            data: EFD as u64,
        };
        epoll_ctl(EP, EPOLL_CTL_ADD, EFD, &mut ev);
        pipe((&raw mut PIPEFD).cast());
        write(PIPEFD[1], c"p".as_ptr().cast(), 1); // read after the snapshot
        let mut t: pthread_t = 0;
        let mut s: pthread_t = 0;
        let mut l: pthread_t = 0;
        pthread_create(&mut t, core::ptr::null(), helper, null_mut());
        pthread_create(&mut s, core::ptr::null(), spinner, null_mut());
        pthread_create(&mut l, core::ptr::null(), late_reader, null_mut());
        usleep(10000); // the helper waits in epoll_wait at the snapshot
        n = read(3, entry.cast(), 64 - 1);
        *entry.add(if n > 0 { n as usize } else { 0 }) = 0;
        if *entry == b'+' as c_char {
            // A nested startup's: the next read, the run's entry, is the
            // second snapshot point.
            let prefix = (&raw mut PREFIX).cast::<c_char>();
            *prefix = b' ' as c_char;
            for i in 0..n as usize {
                *prefix.add(i + 1) = *entry.add(i);
            }
            let log = fopen(c"/out/log".as_ptr(), c"a".as_ptr());
            fputs(c"startup".as_ptr(), log);
            fputs(prefix, log);
            fputs(c"\n".as_ptr(), log);
            fclose(log);
            n = read(3, entry.cast(), 64 - 1);
            *entry.add(if n > 0 { n as usize } else { 0 }) = 0;
        }
        LATE_AT_ENTRY.store(LATE.load(Ordering::Acquire), Ordering::Release);
        GO.store(1, Ordering::Release);
        pthread_join(s, null_mut());
        let one: u64 = 1;
        write(EFD, (&raw const one).cast(), size_of::<u64>());
        pthread_join(t, null_mut());
        pthread_join(l, null_mut());
        0
    }
}
