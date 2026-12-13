//! Opens a file whose bytes come late (the harness's `Late`: 100 ms
//! after they're first asked for), while a signal comes for it halfway
//! (50 ms). The wait for the bytes is uninterruptible: the open succeeds,
//! and the signal's handler runs once the bytes came, before the open
//! returns to the program.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_void};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[repr(C)]
struct timespec {
    tv_sec: c_long,
    tv_nsec: c_long,
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn printf(format: *const c_char, ...) -> c_int;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    fn signal(sig: c_int, handler: extern "C" fn(c_int)) -> usize;
    fn clock_gettime(clock: c_int, ts: *mut timespec) -> c_int;
}

const SIGUSR1: c_int = 10;
const CLOCK_MONOTONIC: c_int = 1;

static mut START_MS: i64 = 0;
/// When the handler ran, in ms since the start; -1: not yet.
static mut HANDLED_MS: i64 = -1;

fn now_ms() -> i64 {
    let mut ts = timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { clock_gettime(CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as i64 * 1000 + ts.tv_nsec as i64 / 1_000_000
}

extern "C" fn on_usr1(_sig: c_int) {
    unsafe { HANDLED_MS = now_ms() - START_MS };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        signal(SIGUSR1, on_usr1);
        START_MS = now_ms();
        let fd = open(c"/late/f".as_ptr(), 0);
        let handled = HANDLED_MS;
        let mut buf = [0u8; 16];
        let n = if fd >= 0 { read(fd, buf.as_mut_ptr().cast(), buf.len()) } else { -1 };
        printf(c"open: %s\n".as_ptr(), if fd >= 0 { c"ok".as_ptr() } else { c"failed".as_ptr() });
        printf(c"read: %.*s\n".as_ptr(), n.max(0) as c_int, buf.as_ptr());
        printf(
            c"signal handled before the open returned: %s\n".as_ptr(),
            if handled >= 0 { c"yes".as_ptr() } else { c"no".as_ptr() },
        );
        // The bytes came 100 ms after the open asked; the signal at 50 ms.
        printf(
            c"signal handled only once the bytes came: %s\n".as_ptr(),
            if handled >= 90 { c"yes".as_ptr() } else { c"no".as_ptr() },
        );
        0
    }
}
