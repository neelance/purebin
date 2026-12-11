//! Threads of one process on several cores at once. Two threads pass a
//! turn back and forth without syscalls, which finishes only if they run at
//! the same time (taking turns on one core, each pass would wait for the
//! timer's slice). Then eight threads at once touch the same pages first
//! (demand-zero faults), write the same shared pages of the binary's data
//! (copy-on-write), and map, write and unmap memory of their own. Last, a
//! buffer longer than any address space is refused at once (EFAULT).

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_void};
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicI32, Ordering};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[repr(C)]
struct FILE {
    _private: [u8; 0],
}

/// musl's `pthread_t`: a pointer.
#[allow(non_camel_case_types)]
type pthread_t = *mut c_void;

#[repr(C)]
struct iovec {
    iov_base: *mut c_void,
    iov_len: usize,
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    static mut stdout: *mut FILE;
    fn printf(format: *const c_char, ...) -> c_int;
    fn fflush(f: *mut FILE) -> c_int;
    fn __errno_location() -> *mut c_int;
    fn pthread_create(
        t: *mut pthread_t,
        attr: *const c_void,
        start: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        arg: *mut c_void,
    ) -> c_int;
    fn pthread_join(t: pthread_t, ret: *mut *mut c_void) -> c_int;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        off: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn writev(fd: c_int, iov: *const iovec, n: c_int) -> isize;
}

const ROUNDS: c_int = 20000;
const THREADS: usize = 8;
const PAGE: usize = 4096;
const ZERO_PAGES: usize = 4096;
const DATA_PAGES: usize = 64;
const CHURN: c_int = 200;
/// `long`s in a page.
const LONGS: usize = PAGE / size_of::<c_long>();

const PROT_READ: c_int = 1;
const PROT_WRITE: c_int = 2;
const MAP_PRIVATE: c_int = 0x02;
const MAP_ANONYMOUS: c_int = 0x20;
const EFAULT: c_int = 14;

static TURN: AtomicI32 = AtomicI32::new(0);

unsafe extern "C" fn pong(_arg: *mut c_void) -> *mut c_void {
    for _ in 0..ROUNDS {
        while TURN.load(Ordering::Acquire) != 1 {}
        TURN.store(0, Ordering::Release);
    }
    null_mut()
}

static mut ZERO: *mut c_long = null_mut();
// Initialized, so in the binary's data: its pages are shared until written.
static mut DATA: [c_long; DATA_PAGES * LONGS] = {
    let mut data = [0; DATA_PAGES * LONGS];
    data[0] = 1;
    data
};
static START: AtomicI32 = AtomicI32::new(0);

unsafe extern "C" fn toucher(arg: *mut c_void) -> *mut c_void {
    let me = arg as c_long;
    unsafe {
        while START.load(Ordering::Acquire) == 0 {}
        for p in 0..ZERO_PAGES {
            *ZERO.add(p * LONGS + me as usize) = me + 1;
        }
        let data = (&raw mut DATA).cast::<c_long>();
        for p in 0..DATA_PAGES {
            *data.add(p * LONGS + 8 + me as usize) = me + 1;
        }
        for _ in 0..CHURN {
            let m = mmap(
                null_mut(),
                16 * PAGE,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE | MAP_ANONYMOUS,
                -1,
                0,
            )
            .cast::<c_long>();
            for p in 0..16 {
                *m.add(p * LONGS) = me;
            }
            for p in 0..16 {
                if *m.add(p * LONGS) != me {
                    return 1 as *mut c_void;
                }
            }
            munmap(m.cast(), 16 * PAGE);
        }
    }
    null_mut()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let mut t: pthread_t = null_mut();
        pthread_create(&mut t, null(), pong, null_mut());
        for _ in 0..ROUNDS {
            TURN.store(1, Ordering::Release);
            while TURN.load(Ordering::Acquire) != 0 {}
        }
        pthread_join(t, null_mut());
        printf(c"ping-pong: %d passes each way\n".as_ptr(), ROUNDS);

        ZERO = mmap(
            null_mut(),
            ZERO_PAGES * PAGE,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        )
        .cast();
        let mut ts: [pthread_t; THREADS] = [null_mut(); THREADS];
        for i in 0..THREADS {
            pthread_create(&mut ts[i], null(), toucher, i as *mut c_void);
        }
        START.store(1, Ordering::Release);
        let mut bad: c_int = 0;
        for i in 0..THREADS {
            let mut r: *mut c_void = null_mut();
            pthread_join(ts[i], &mut r);
            bad += c_int::from(!r.is_null());
        }
        let mut zero_ok: c_int = 0;
        let mut data_ok: c_int = 0;
        for p in 0..ZERO_PAGES {
            let mut all = true;
            for i in 0..THREADS {
                all &= *ZERO.add(p * LONGS + i) == i as c_long + 1;
            }
            zero_ok += c_int::from(all);
        }
        let data = (&raw const DATA).cast::<c_long>();
        for p in 0..DATA_PAGES {
            let mut all = true;
            for i in 0..THREADS {
                all &= *data.add(p * LONGS + 8 + i) == i as c_long + 1;
            }
            data_ok += c_int::from(all);
        }
        printf(
            c"demand-zero pages with every thread's write: %d of %d\n".as_ptr(),
            zero_ok,
            ZERO_PAGES as c_int,
        );
        printf(
            c"copy-on-write pages with every thread's write: %d of %d\n".as_ptr(),
            data_ok,
            DATA_PAGES as c_int,
        );
        printf(
            c"threads whose own mappings held their writes: %d of %d\n".as_ptr(),
            THREADS as c_int - bad,
            THREADS as c_int,
        );
        fflush(stdout);

        let huge = iovec {
            iov_base: (&raw mut DATA).cast(),
            iov_len: 1 << 60,
        };
        let n = writev(1, &huge, 1);
        printf(
            c"writev of 2^60 bytes: %s\n".as_ptr(),
            if n == -1 && *__errno_location() == EFAULT {
                c"EFAULT".as_ptr()
            } else {
                c"something else".as_ptr()
            },
        );
        0
    }
}
