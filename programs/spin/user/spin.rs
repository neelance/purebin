//! Two threads that wait for each other by spinning on a flag, without a
//! syscall in the loop: only preemption by the timer lets the other one run.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_void};
use core::ptr::{null, null_mut};
use core::sync::atomic::AtomicI32;
use core::sync::atomic::Ordering::{Acquire, Release};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

type PthreadT = *mut c_void;

#[repr(C)]
struct timespec {
    tv_sec: i64,
    tv_nsec: c_long,
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn printf(format: *const c_char, ...) -> c_int;
    fn pthread_create(
        t: *mut PthreadT,
        attr: *const c_void,
        f: extern "C" fn(*mut c_void) -> *mut c_void,
        arg: *mut c_void,
    ) -> c_int;
    fn pthread_join(t: PthreadT, ret: *mut *mut c_void) -> c_int;
    fn nanosleep(req: *const timespec, rem: *mut timespec) -> c_int;
}

static GO: AtomicI32 = AtomicI32::new(0);
static DONE: AtomicI32 = AtomicI32::new(0);
static mut WORKER_SPINS: c_long = 0;
static mut MAIN_SPINS: c_long = 0;

extern "C" fn worker(_arg: *mut c_void) -> *mut c_void {
    // The main thread sleeps, then sets `go`: its deadline must interrupt
    // this loop.
    while GO.load(Acquire) == 0 {
        unsafe { WORKER_SPINS += 1 };
    }
    DONE.store(1, Release);
    null_mut()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let mut t: PthreadT = null_mut();
        pthread_create(&mut t, null(), worker, null_mut());
        let ms5 = timespec {
            tv_sec: 0,
            tv_nsec: 5 * 1000 * 1000,
        };
        nanosleep(&ms5, null_mut()); // the worker starts spinning
        GO.store(1, Release);
        // The worker sets `done` once it runs again: the end of this thread's
        // slice must interrupt this loop.
        while DONE.load(Acquire) == 0 {
            MAIN_SPINS += 1;
        }
        pthread_join(t, null_mut());
        printf(
            c"the worker saw go after spinning: %s\n".as_ptr(),
            if WORKER_SPINS > 0 { c"yes" } else { c"no" }.as_ptr(),
        );
        printf(c"main saw done: yes\n".as_ptr());
        0
    }
}
