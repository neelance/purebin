//! Stopping cleanly on SIGINT, SIGTERM and SIGHUP: the processes xtask
//! started (QEMU, vmnet-helper, gvproxy) are stopped and its temp dirs
//! removed, whoever sent the signal. Ctrl-C reaches them anyway, since the
//! terminal signals the whole process group; `kill <xtask>` or a closed
//! terminal doesn't, and would leave QEMU and vmnet-helper running.
//!
//! The handler only writes the signal's number to a socket. A thread
//! reading it does the rest, none of which is safe in a signal handler.

use core::ffi;
use std::io::Read;
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};
use std::{fs, process, thread};

const SIGHUP: i32 = 1;
const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;

unsafe extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    fn write(fd: i32, buf: *const ffi::c_void, len: usize) -> isize;
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Running processes xtask started.
static CHILDREN: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// Temp dirs to remove.
static DIRS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
/// The socket the handler writes to.
static WAKE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(sig: i32) {
    let byte = sig as u8;
    // SAFETY: write(2) is async-signal-safe; the fd stays open for good.
    unsafe { write(WAKE.load(Ordering::Relaxed), (&raw const byte).cast(), 1) };
}

/// Installs the handlers, once, at start.
pub(crate) fn install() {
    let Ok((mut read, write)) = UnixStream::pair() else {
        return;
    };
    WAKE.store(write.into_raw_fd(), Ordering::Relaxed);
    thread::spawn(move || {
        let mut sig = [0u8];
        if read.read_exact(&mut sig).is_ok() {
            stop(sig[0] as i32);
        }
    });
    for sig in [SIGHUP, SIGINT, SIGTERM] {
        // SAFETY: the handler only calls write(2).
        unsafe { signal(sig, on_signal) };
    }
}

fn stop(sig: i32) -> ! {
    for &pid in CHILDREN.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        // SAFETY: plain kill(2) on a child we started and haven't reaped.
        unsafe { kill(pid as i32, SIGTERM) };
    }
    for dir in DIRS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        let _ = fs::remove_dir_all(dir);
    }
    process::exit(128 + sig);
}

/// Stops process `pid` on a signal, until [`forget_child`], called right
/// after reaping it.
pub(crate) fn child(pid: u32) {
    CHILDREN.lock().unwrap_or_else(|e| e.into_inner()).push(pid);
}

pub(crate) fn forget_child(pid: u32) {
    CHILDREN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|&p| p != pid);
}

/// Removes `dir` on a signal, until [`forget_dir`].
pub(crate) fn dir(dir: PathBuf) {
    DIRS.lock().unwrap_or_else(|e| e.into_inner()).push(dir);
}

pub(crate) fn forget_dir(dir: &PathBuf) {
    DIRS.lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|d| d != dir);
}
