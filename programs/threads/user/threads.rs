//! threads: pthreads on purebin. Checks that each thread's FP/SIMD registers
//! and thread pointer (TLS) survive switches between threads, and exercises
//! pthread_create/join, a mutex, a condition variable and nanosleep.

#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::ffi::{c_char, c_int, c_long, c_ulong, c_void};
use core::ptr::{null, null_mut};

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

/// musl's `pthread_mutex_t` on aarch64: 40 bytes, all zeros initially.
#[repr(C)]
struct PthreadMutexT {
    i: [c_int; 10],
}

/// musl's `pthread_cond_t` on aarch64: 48 bytes, all zeros initially.
#[repr(C)]
struct PthreadCondT {
    i: [c_int; 12],
}

const PTHREAD_MUTEX_INITIALIZER: PthreadMutexT = PthreadMutexT { i: [0; 10] };
const PTHREAD_COND_INITIALIZER: PthreadCondT = PthreadCondT { i: [0; 12] };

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
        attr: *const PthreadAttrT,
        f: extern "C" fn(*mut c_void) -> *mut c_void,
        arg: *mut c_void,
    ) -> c_int;
    fn pthread_join(t: PthreadT, ret: *mut *mut c_void) -> c_int;
    fn pthread_attr_init(attr: *mut PthreadAttrT) -> c_int;
    fn pthread_attr_setstacksize(attr: *mut PthreadAttrT, size: usize) -> c_int;
    fn pthread_mutex_lock(m: *mut PthreadMutexT) -> c_int;
    fn pthread_mutex_unlock(m: *mut PthreadMutexT) -> c_int;
    fn pthread_cond_wait(c: *mut PthreadCondT, m: *mut PthreadMutexT) -> c_int;
    fn pthread_cond_broadcast(c: *mut PthreadCondT) -> c_int;
    fn nanosleep(req: *const timespec, rem: *mut timespec) -> c_int;
}

const THREADS: usize = 4;
const ROUNDS: c_ulong = 200;
// More than the kernel's thread table starts with (256), all alive at once.
const MANY: usize = 600;

// `static __thread unsigned long tls_tag;` in C: Rust's `#[thread_local]`
// isn't stable, so the variable is in `.tbss`, reached from the thread
// pointer as a C compiler does it (local-exec).
global_asm!(
    ".section .tbss,\"awT\",@nobits",
    ".p2align 3",
    "tls_tag:",
    ".zero 8",
    ".text",
);

fn tls_tag() -> *mut c_ulong {
    let p: *mut c_ulong;
    #[cfg(target_arch = "x86_64")]
    unsafe {
        asm!(
            "mov {p}, qword ptr fs:[0]",
            "lea {p}, [{p} + tls_tag@TPOFF]",
            p = out(reg) p,
            options(nostack, pure, readonly, preserves_flags),
        );
    }
    #[cfg(target_arch = "aarch64")]
    unsafe {
        asm!(
            "mrs {p}, tpidr_el0",
            "add {p}, {p}, #:tprel_hi12:tls_tag, lsl #12",
            "add {p}, {p}, #:tprel_lo12_nc:tls_tag",
            p = out(reg) p,
            options(nomem, nostack, pure, preserves_flags),
        );
    }
    p
}

static mut MU: PthreadMutexT = PTHREAD_MUTEX_INITIALIZER;
static mut CV: PthreadCondT = PTHREAD_COND_INITIALIZER;
static mut COUNTER: c_int = 0;
static mut READY: c_int = 0;
static mut GO: c_int = 0;
static mut FP_BAD: [c_int; THREADS] = [0; THREADS];
static mut TLS_BAD: [c_int; THREADS] = [0; THREADS];

// Puts `tag` into v0, v16 and v31 (both halves) and FPCR's rounding mode,
// yields with a raw syscall (another thread runs and does the same with its
// own tag), and returns 1 if all of it is still there.
#[cfg(target_arch = "aarch64")]
fn fp_survives_yield(tag: c_ulong, rmode: c_ulong) -> c_int {
    let (lo0, lo16, lo31, hi31, fpcr): (c_ulong, c_ulong, c_ulong, c_ulong, c_ulong);
    unsafe {
        asm!(
            "mrs x9, fpcr",
            "bic x9, x9, #(3 << 22)",
            "orr x9, x9, {rm}",
            "msr fpcr, x9",
            "dup v0.2d, {t}",
            "dup v16.2d, {t}",
            "dup v31.2d, {t}",
            "mov x8, #124", // sched_yield
            "svc #0",
            "fmov {lo0}, d0",
            "fmov {lo16}, d16",
            "fmov {lo31}, d31",
            "mov {hi31}, v31.d[1]",
            "mrs {fpcr}, fpcr",
            lo0 = out(reg) lo0,
            lo16 = out(reg) lo16,
            lo31 = out(reg) lo31,
            hi31 = out(reg) hi31,
            fpcr = out(reg) fpcr,
            t = in(reg) tag,
            rm = in(reg) rmode << 22,
            out("x0") _,
            out("x8") _,
            out("x9") _,
            out("v0") _,
            out("v16") _,
            out("v31") _,
        );
    }
    (lo0 == tag && lo16 == tag && lo31 == tag && hi31 == tag && ((fpcr >> 22) & 3) == rmode)
        as c_int
}

// The same on x86_64: xmm0, xmm8 and xmm15 (both halves) and MXCSR's
// rounding control.
#[cfg(target_arch = "x86_64")]
fn fp_survives_yield(tag: c_ulong, rmode: c_ulong) -> c_int {
    let (lo0, lo8, lo15, hi15, mxcsr): (c_ulong, c_ulong, c_ulong, c_ulong, u32);
    let mut csr: u32 = 0;
    unsafe {
        asm!(
            "stmxcsr [{csr}]",
            "and dword ptr [{csr}], 0xffff9fff",
            "or dword ptr [{csr}], {rm:e}",
            "ldmxcsr [{csr}]",
            "movq xmm0, {t}",
            "punpcklqdq xmm0, xmm0",
            "movdqa xmm8, xmm0",
            "movdqa xmm15, xmm0",
            "mov eax, 24", // sched_yield
            "syscall",
            "movq {lo0}, xmm0",
            "movq {lo8}, xmm8",
            "movq {lo15}, xmm15",
            "pextrq {hi15}, xmm15, 1",
            "stmxcsr [{csr}]",
            csr = in(reg) &raw mut csr,
            lo0 = out(reg) lo0,
            lo8 = out(reg) lo8,
            lo15 = out(reg) lo15,
            hi15 = out(reg) hi15,
            t = in(reg) tag,
            rm = in(reg) rmode << 13,
            out("rax") _,
            out("rcx") _,
            out("r11") _,
            out("xmm0") _,
            out("xmm8") _,
            out("xmm15") _,
        );
        mxcsr = csr;
    }
    (lo0 == tag && lo8 == tag && lo15 == tag && hi15 == tag && ((mxcsr >> 13) & 3) as c_ulong == rmode)
        as c_int
}

extern "C" fn worker(arg: *mut c_void) -> *mut c_void {
    let id = arg as c_long as c_int;
    unsafe {
        *tls_tag() = 0x1000 + id as c_ulong;

        pthread_mutex_lock(&raw mut MU);
        READY += 1;
        pthread_cond_broadcast(&raw mut CV);
        while GO == 0 {
            pthread_cond_wait(&raw mut CV, &raw mut MU);
        }
        pthread_mutex_unlock(&raw mut MU);

        for i in 0..ROUNDS {
            if fp_survives_yield(
                0x0123456789abcdef_u64
                    .wrapping_mul((id + 1) as c_ulong)
                    .wrapping_add(i),
                (id & 3) as c_ulong,
            ) == 0
            {
                *(&raw mut FP_BAD).cast::<c_int>().add(id as usize) += 1;
            }
            if *tls_tag() != 0x1000 + id as c_ulong {
                *(&raw mut TLS_BAD).cast::<c_int>().add(id as usize) += 1;
            }
            pthread_mutex_lock(&raw mut MU);
            COUNTER += 1;
            pthread_mutex_unlock(&raw mut MU);
        }
        let ts = timespec {
            tv_sec: 0,
            tv_nsec: 1000000 * (id as c_long + 1),
        };
        nanosleep(&ts, null_mut());
    }
    (id as c_long * 10) as *mut c_void
}

static mut MANY_MU: PthreadMutexT = PTHREAD_MUTEX_INITIALIZER;
static mut MANY_CV: PthreadCondT = PTHREAD_COND_INITIALIZER;
static mut MANY_STARTED: c_int = 0;
static mut MANY_GO: c_int = 0;

// Waits until all MANY threads exist, so they're alive at once.
extern "C" fn waiter(arg: *mut c_void) -> *mut c_void {
    unsafe {
        pthread_mutex_lock(&raw mut MANY_MU);
        MANY_STARTED += 1;
        pthread_cond_broadcast(&raw mut MANY_CV);
        while MANY_GO == 0 {
            pthread_cond_wait(&raw mut MANY_CV, &raw mut MANY_MU);
        }
        pthread_mutex_unlock(&raw mut MANY_MU);
    }
    arg
}

fn many_at_once() {
    static mut T: [PthreadT; MANY] = [null_mut(); MANY];
    unsafe {
        let mut attr = PthreadAttrT { s: [0; 7] };
        pthread_attr_init(&mut attr);
        pthread_attr_setstacksize(&mut attr, 16384);
        let mut created: c_int = 0;
        for i in 0..MANY {
            created +=
                (pthread_create(&raw mut T[i], &attr, waiter, i as *mut c_void) == 0) as c_int;
        }
        pthread_mutex_lock(&raw mut MANY_MU);
        while MANY_STARTED < created {
            pthread_cond_wait(&raw mut MANY_CV, &raw mut MANY_MU);
        }
        let alive = MANY_STARTED;
        MANY_GO = 1;
        pthread_cond_broadcast(&raw mut MANY_CV);
        pthread_mutex_unlock(&raw mut MANY_MU);
        let mut sum: c_long = 0;
        for i in 0..created as usize {
            let mut ret: *mut c_void = null_mut();
            pthread_join(*(&raw const T).cast::<PthreadT>().add(i), &mut ret);
            sum += ret as c_long;
        }
        printf(
            c"threads alive at once: %d, sum of ids: %ld\n".as_ptr(),
            alive,
            sum,
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let mut t: [PthreadT; THREADS] = [null_mut(); THREADS];
        for i in 0..THREADS {
            pthread_create(&mut t[i], null(), worker, i as *mut c_void);
        }

        pthread_mutex_lock(&raw mut MU);
        while READY < THREADS as c_int {
            pthread_cond_wait(&raw mut CV, &raw mut MU);
        }
        GO = 1;
        pthread_cond_broadcast(&raw mut CV);
        pthread_mutex_unlock(&raw mut MU);

        let mut sum: c_long = 0;
        for i in 0..THREADS {
            let mut ret: *mut c_void = null_mut();
            pthread_join(t[i], &mut ret);
            sum += ret as c_long;
        }
        let (mut fp, mut tls): (c_int, c_int) = (0, 0);
        for i in 0..THREADS {
            fp += FP_BAD[i];
            tls += TLS_BAD[i];
        }
        printf(
            c"threads joined: %d, sum of results: %ld\n".as_ptr(),
            THREADS as c_int,
            sum,
        );
        printf(c"counter: %d\n".as_ptr(), COUNTER);
        printf(c"FP/SIMD registers lost: %d\n".as_ptr(), fp);
        printf(c"TLS mix-ups: %d\n".as_ptr(), tls);
        many_at_once();
        0
    }
}
