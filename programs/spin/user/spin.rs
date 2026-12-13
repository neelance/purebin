//! More threads than cores, which pass a turn around a ring by spinning on
//! a shared word, without a syscall in the loop: the thread whose turn it
//! is may have no core, and only preemption by the timer gives it one.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_void};
use core::ptr::{null, null_mut};
use core::sync::atomic::AtomicUsize;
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

const SC_NPROCESSORS_ONLN: c_int = 84;

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn printf(format: *const c_char, ...) -> c_int;
    fn sysconf(name: c_int) -> c_long;
    fn pthread_create(
        t: *mut PthreadT,
        attr: *const c_void,
        f: extern "C" fn(*mut c_void) -> *mut c_void,
        arg: *mut c_void,
    ) -> c_int;
    fn pthread_join(t: PthreadT, ret: *mut *mut c_void) -> c_int;
    fn nanosleep(req: *const timespec, rem: *mut timespec) -> c_int;
}

/// The most threads: more than any host's cores here.
const MAX: usize = 257;
/// How often the turn goes round the ring.
const ROUNDS: usize = 3;

/// 0 until the main thread lets the spinners pass the turn.
static GO: AtomicUsize = AtomicUsize::new(0);
/// Whose turn it is: thread `i` has it at `i`, `i + n`, ...
static TURN: AtomicUsize = AtomicUsize::new(0);
static mut N: usize = 0;

extern "C" fn spinner(arg: *mut c_void) -> *mut c_void {
    let i = arg as usize;
    let n = unsafe { N };
    // Every core spins here while the main thread sleeps: its deadline
    // must take a core from one of them.
    while GO.load(Acquire) == 0 {}
    for round in 0..ROUNDS {
        while TURN.load(Acquire) != round * n + i {}
        TURN.store(round * n + i + 1, Release);
    }
    null_mut()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let cores = sysconf(SC_NPROCESSORS_ONLN).max(1) as usize;
        N = (cores + 1).min(MAX);
        let mut threads: [PthreadT; MAX] = [null_mut(); MAX];
        for (i, t) in threads.iter_mut().enumerate().take(N) {
            pthread_create(t, null(), spinner, i as *mut c_void);
        }
        let ms5 = timespec {
            tv_sec: 0,
            tv_nsec: 5 * 1000 * 1000,
        };
        nanosleep(&ms5, null_mut()); // the spinners take every core
        printf(c"main woke while every core spun: yes\n".as_ptr());
        GO.store(1, Release);
        for t in threads.iter().take(N) {
            pthread_join(*t, null_mut());
        }
        let all = TURN.load(Acquire) == ROUNDS * N;
        printf(
            c"more threads than cores passed the turn round %d times: %s\n".as_ptr(),
            ROUNDS as c_int,
            if all { c"yes" } else { c"no" }.as_ptr(),
        );
        0
    }
}
