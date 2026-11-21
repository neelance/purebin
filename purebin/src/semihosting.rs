//! Arm semihosting: lets the kernel talk to the QEMU host.
//! Requires `-semihosting-config enable=on,target=native`.

use core::arch::asm;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicIsize, Ordering};

const SYS_OPEN: u64 = 0x01;
const SYS_WRITE: u64 = 0x05;
const SYS_EXIT: u64 = 0x18;
const ADP_STOPPED_APPLICATION_EXIT: u64 = 0x2_0026;
/// Opening ":tt" with this mode gives the host's stderr.
const MODE_APPEND: usize = 8;

unsafe fn call(op: u64, param: usize) -> isize {
    let ret: isize;
    unsafe {
        asm!("hlt #0xf000", inout("x0") op as isize => ret, in("x1") param, options(nostack));
    }
    ret
}

static STDERR: AtomicIsize = AtomicIsize::new(-1);

fn stderr() -> isize {
    let h = STDERR.load(Ordering::Relaxed);
    if h >= 0 {
        return h;
    }
    let name = b":tt\0";
    let block = [name.as_ptr() as usize, MODE_APPEND, name.len() - 1];
    let h = unsafe { call(SYS_OPEN, block.as_ptr() as usize) };
    STDERR.store(h, Ordering::Relaxed);
    h
}

/// Writes raw bytes to the host's stderr.
pub fn write_stderr(bytes: &[u8]) {
    let block = [stderr() as usize, bytes.as_ptr() as usize, bytes.len()];
    unsafe { call(SYS_WRITE, block.as_ptr() as usize) };
}

/// Ends emulation; QEMU exits with `code`.
pub fn exit(code: u32) -> ! {
    let block = [ADP_STOPPED_APPLICATION_EXIT, code as u64];
    unsafe { call(SYS_EXIT, block.as_ptr() as usize) };
    loop {
        unsafe { asm!("wfe", options(nomem, nostack)) };
    }
}

pub struct Stderr;

impl Write for Stderr {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        write_stderr(s.as_bytes());
        Ok(())
    }
}

#[doc(hidden)]
pub fn _log(args: fmt::Arguments) {
    let _ = writeln!(Stderr, "[kernel] {args}");
}

/// Kernel diagnostic line on the host's stderr, prefixed with `[kernel]`.
#[macro_export]
macro_rules! klog {
    ($($arg:tt)*) => { $crate::semihosting::_log(format_args!($($arg)*)) };
}
