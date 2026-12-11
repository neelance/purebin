//! Micro-benchmarks for comparing CPU emulation and hardware acceleration.
//! Prints timings (not deterministic), so this program has no expected.txt.

#![no_std]
#![no_main]

#[cfg(target_arch = "aarch64")]
use core::arch::asm;
use core::ffi::{c_char, c_int, c_long, c_ulong, c_ulonglong, c_void};
use core::ptr::{null, null_mut};
use core::sync::atomic::AtomicI32;
use core::sync::atomic::Ordering::SeqCst;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

type PthreadT = *mut c_void;

/// musl's `pthread_attr_t` on aarch64: 56 bytes.
#[repr(C)]
struct PthreadAttrT {
    s: [c_ulong; 7],
}

#[repr(C)]
struct timespec {
    tv_sec: i64,
    tv_nsec: c_long,
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn printf(format: *const c_char, ...) -> c_int;
    fn atol(s: *const c_char) -> c_long;
    fn malloc(size: usize) -> *mut u8;
    fn memset(p: *mut c_void, c: c_int, n: usize) -> *mut c_void;
    fn clock_gettime(clock: c_int, ts: *mut timespec) -> c_int;
    fn sched_yield() -> c_int;
    fn syscall(nr: c_long, ...) -> c_long;
    fn pthread_create(
        t: *mut PthreadT,
        attr: *const PthreadAttrT,
        f: extern "C" fn(*mut c_void) -> *mut c_void,
        arg: *mut c_void,
    ) -> c_int;
    fn pthread_join(t: PthreadT, ret: *mut *mut c_void) -> c_int;
    fn pthread_attr_init(attr: *mut PthreadAttrT) -> c_int;
    fn pthread_attr_setstacksize(attr: *mut PthreadAttrT, size: usize) -> c_int;
}

#[cfg(target_arch = "aarch64")]
const SYS_FUTEX: c_long = 98;
#[cfg(target_arch = "x86_64")]
const SYS_FUTEX: c_long = 202;
#[cfg(target_arch = "aarch64")]
const SYS_GETPID: c_long = 172;
#[cfg(target_arch = "x86_64")]
const SYS_GETPID: c_long = 39;
const FUTEX_WAIT_PRIVATE: c_int = 128;
const FUTEX_WAKE_PRIVATE: c_int = 129;
const CLOCK_MONOTONIC: c_int = 1;

fn now_ns() -> u64 {
    let mut ts = timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { clock_gettime(CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec as u64)
        .wrapping_mul(1000000000)
        .wrapping_add(ts.tv_nsec as u64)
}

static TURN: AtomicI32 = AtomicI32::new(0);
static mut PASSES: c_long = 0;

fn futex_wait(a: &AtomicI32, v: c_int) {
    unsafe { syscall(SYS_FUTEX, a.as_ptr(), FUTEX_WAIT_PRIVATE, v, 0 as c_int) };
}
fn futex_wake(a: &AtomicI32) {
    unsafe { syscall(SYS_FUTEX, a.as_ptr(), FUTEX_WAKE_PRIVATE, 1 as c_int) };
}

// Takes turns with the main thread: waits for `turn` to be 1, sets it 0.
extern "C" fn pong(_arg: *mut c_void) -> *mut c_void {
    for _ in 0..unsafe { PASSES } {
        loop {
            let t = TURN.load(SeqCst);
            if t == 1 {
                break;
            }
            futex_wait(&TURN, t);
        }
        TURN.store(0, SeqCst);
        futex_wake(&TURN);
    }
    null_mut()
}

static PARKED_WORD: AtomicI32 = AtomicI32::new(0);
extern "C" fn parked(_arg: *mut c_void) -> *mut c_void {
    while PARKED_WORD.load(SeqCst) == 0 {
        futex_wait(&PARKED_WORD, 0);
    }
    null_mut()
}

static YIELDING: AtomicI32 = AtomicI32::new(1);
extern "C" fn yielder(_arg: *mut c_void) -> *mut c_void {
    while YIELDING.load(SeqCst) != 0 {
        unsafe { sched_yield() };
    }
    null_mut()
}

// Threads: a futex ping-pong between two (a wake and a wait each way per
// pass), and sched_yield while another thread yields too.
unsafe fn threads(label: *const c_char, scale: c_long) {
    unsafe {
        PASSES = 20000 * scale;
        let passes = PASSES;
        TURN.store(0, SeqCst);
        let mut t: PthreadT = null_mut();
        pthread_create(&mut t, null(), pong, null_mut());
        let mut t0 = now_ns();
        for _ in 0..passes {
            TURN.store(1, SeqCst);
            futex_wake(&TURN);
            loop {
                let v = TURN.load(SeqCst);
                if v == 0 {
                    break;
                }
                futex_wait(&TURN, v);
            }
        }
        let mut t1 = now_ns();
        pthread_join(t, null_mut());
        printf(
            c"futex:    %s%ld passes, %.0f ns/pass\n".as_ptr(),
            label,
            passes,
            (t1 - t0) as f64 / passes as f64,
        );

        let mut n: c_long = 100000 * scale;
        YIELDING.store(1, SeqCst);
        pthread_create(&mut t, null(), yielder, null_mut());
        t0 = now_ns();
        for _ in 0..n {
            sched_yield();
        }
        t1 = now_ns();
        YIELDING.store(0, SeqCst);
        pthread_join(t, null_mut());
        printf(
            c"yield:    %s%ld calls, %.0f ns/call\n".as_ptr(),
            label,
            n,
            (t1 - t0) as f64 / n as f64,
        );

        n = 200000 * scale;
        let mut sum: c_long = 0;
        t0 = now_ns();
        for _ in 0..n {
            sum += syscall(SYS_GETPID);
        }
        t1 = now_ns();
        printf(
            c"syscall:  %s%ld getpid calls, %.1f ns/call (check %ld)\n".as_ptr(),
            label,
            n,
            (t1 - t0) as f64 / n as f64,
            sum,
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        let scale: c_long = if argc > 1 { atol(*argv.add(1)) } else { 1 };
        #[cfg(target_arch = "aarch64")]
        {
            let freq: u64;
            asm!("mrs {}, cntfrq_el0", out(reg) freq);
            printf(
                c"counter frequency: %llu Hz\n".as_ptr(),
                freq as c_ulonglong,
            );
        }

        // 1. Syscall round trip: getpid through the raw syscall (no libc caching).
        let n: c_long = 200000 * scale;
        let mut t0 = now_ns();
        let mut sum: c_long = 0;
        for _ in 0..n {
            sum += syscall(SYS_GETPID);
        }
        let mut t1 = now_ns();
        printf(
            c"syscall:  %ld getpid calls, %.1f ns/call (check %ld)\n".as_ptr(),
            n,
            (t1 - t0) as f64 / n as f64,
            sum,
        );

        // 2. Pure computation: xorshift64* with no memory traffic.
        let iters: c_long = 50000000 * scale;
        let (mut x, mut acc): (u64, u64) = (0x9e3779b97f4a7c15, 0);
        t0 = now_ns();
        for _ in 0..iters {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            acc = acc.wrapping_add(x.wrapping_mul(0x2545f4914f6cdd1d));
        }
        t1 = now_ns();
        printf(
            c"compute:  %ld iterations, %.2f ns/iter (check %llu)\n".as_ptr(),
            iters,
            (t1 - t0) as f64 / iters as f64,
            (acc & 0xffff) as c_ulonglong,
        );

        // 3. Memory: allocate 32 MiB (the kernel maps and zeroes it up front), then touch it.
        let len: usize = 32 << 20;
        t0 = now_ns();
        let p = malloc(len);
        let t_alloc = now_ns();
        if p.is_null() {
            printf(c"malloc failed\n".as_ptr());
            return 1;
        }
        memset(p.cast(), 0xab, len);
        let t_fill = now_ns();
        let mut s: c_ulong = 0;
        for i in (0..len).step_by(4096) {
            s += c_ulong::from(*p.add(i));
        }
        printf(
            c"memory:   32 MiB malloc %.2f ms, memset %.2f ms (%.2f GB/s) (check %lu)\n".as_ptr(),
            (t_alloc - t0) as f64 / 1e6,
            (t_fill - t_alloc) as f64 / 1e6,
            len as f64 / (t_fill - t_alloc) as f64,
            s,
        );

        threads(c"".as_ptr(), scale);
        // The same with 200 more threads, all waiting: what the scheduler's
        // look at its threads costs.
        const PARKED: usize = 200;
        static mut PARK: [PthreadT; PARKED] = [null_mut(); PARKED];
        let park = (&raw mut PARK).cast::<PthreadT>();
        let mut attr = PthreadAttrT { s: [0; 7] };
        pthread_attr_init(&mut attr);
        pthread_attr_setstacksize(&mut attr, 16384);
        for i in 0..PARKED {
            pthread_create(park.add(i), &attr, parked, null_mut());
        }
        threads(c"200 parked: ".as_ptr(), scale);
        PARKED_WORD.store(1, SeqCst);
        syscall(
            SYS_FUTEX,
            PARKED_WORD.as_ptr(),
            FUTEX_WAKE_PRIVATE,
            PARKED as c_int,
        );
        for i in 0..PARKED {
            pthread_join(*park.add(i), null_mut());
        }
        0
    }
}
