//! The kernel's channel to the host: log lines, the program's stderr, and the
//! exit code. Everything goes to the second UART ([`uart::KERNEL`](crate::uart::KERNEL)), which
//! QEMU writes to its stderr. This works the same with CPU emulation and with
//! hardware acceleration, where Arm semihosting is not available.
//!
//! To exit, the kernel writes [`EXIT_MARKER`] followed by the code and a
//! newline, then powers off with PSCI `SYSTEM_OFF`, unless it announced
//! files ([`FILE_MARKER`]). xtask turns the marker into its own exit code
//! and doesn't show the line.

use core::arch::asm;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::mmu;
use crate::uart::KERNEL;

/// Starts the exit line: `ESC "purebin-exit=" code "\n"`. The escape byte
/// keeps program stderr output from forging it by accident.
pub const EXIT_MARKER: &str = "\x1bpurebin-exit=";

/// Announces a file for the host to copy out of guest memory:
/// `ESC "purebin-file=" len " " addr " " path "\n"`, with `addr` the
/// physical address of the contents in hex. `len` is `-1` and `addr` 0 if
/// the file doesn't exist. Contents are always contiguous in physical
/// memory: in the kernel image or one `mmu::alloc_contiguous` block, both
/// identity-mapped.
///
/// After the exit marker, a kernel that announced files doesn't power off:
/// it waits, and xtask copies the bytes with QEMU's `pmemsave` (over QMP),
/// then quits QEMU. That is far faster than sending bytes over the UART.
pub const FILE_MARKER: &str = "\x1bpurebin-file=";

/// Set once a file was announced: the host will end emulation itself.
static FILES_ANNOUNCED: AtomicBool = AtomicBool::new(false);

/// Announces a file to the host, in [`FILE_MARKER`]'s format.
pub fn export_file(path: &str, data: Option<&[u8]>) {
    FILES_ANNOUNCED.store(true, Ordering::Relaxed);
    match data {
        Some(d) => {
            let addr = d.as_ptr() as usize;
            // The host reads physical memory directly: make sure the bytes
            // are there, not just in this CPU's data cache.
            mmu::clean_dcache(addr, addr + d.len());
            let _ = writeln!(Stderr, "{FILE_MARKER}{} {addr:#x} {path}", d.len());
        }
        None => {
            let _ = writeln!(Stderr, "{FILE_MARKER}-1 0 {path}");
        }
    }
}

/// Writes raw bytes to the host's stderr.
pub fn write_stderr(bytes: &[u8]) {
    KERNEL.write_bytes(bytes);
}

/// Ends emulation: reports `code` to xtask, then powers off. If files were
/// announced, it waits instead for xtask to copy them and quit QEMU.
pub fn exit(code: u32) -> ! {
    let _ = writeln!(Stderr, "{EXIT_MARKER}{code}");
    KERNEL.flush();
    if FILES_ANNOUNCED.load(Ordering::Relaxed) {
        loop {
            // SAFETY: waiting for an interrupt only.
            unsafe { asm!("wfi", options(nomem, nostack)) };
        }
    }
    // QEMU virt's PSCI conduit is HVC: there is no EL2/EL3 firmware.
    // SAFETY: PSCI SYSTEM_OFF: the machine powers off; nothing after it
    // runs.
    unsafe { asm!("hvc #0", in("x0") 0x8400_0008u64, options(nomem, nostack)) };
    loop {
        // SAFETY: waiting for an event only.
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

/// A line formatted before it's written: formatting may take locks (a
/// process's state for a code address), so the output isn't held
/// meanwhile, and a line up to its size isn't interleaved with another
/// core's.
struct Buffered {
    buf: [u8; 1024],
    len: usize,
}

impl Buffered {
    fn flush(&mut self) {
        write_stderr(&self.buf[..self.len]);
        self.len = 0;
    }
}

impl Write for Buffered {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for chunk in s.as_bytes().chunks(self.buf.len()) {
            if self.len + chunk.len() > self.buf.len() {
                self.flush();
            }
            self.buf[self.len..self.len + chunk.len()].copy_from_slice(chunk);
            self.len += chunk.len();
        }
        Ok(())
    }
}

#[doc(hidden)]
pub fn _log(args: fmt::Arguments<'_>) {
    let mut line = Buffered {
        buf: [0; 1024],
        len: 0,
    };
    let _ = writeln!(line, "[kernel] {args}");
    line.flush();
}

/// Kernel diagnostic line on the host's stderr, prefixed with `[kernel]`.
#[macro_export]
macro_rules! klog {
    ($($arg:tt)*) => { $crate::console::_log(format_args!($($arg)*)) };
}
