//! Process lifetime and identity.

use crate::args::UserPtr;
use crate::handler;
use crate::syscall::Errno;

/// Process and thread id. Shortcut: there is exactly one, and it is 1.
pub const PID: u64 = 1;

handler! {
    /// `exit(status)` and `exit_group(status)`: ends the kernel with the status.
    /// Shortcut: single-threaded, so `exit` also ends the whole program.
    pub fn exit(_ctx, status: i32) -> SysResult {
        let code = (status & 0xff) as u32;
        crate::klog!("program exited with code {code}");
        crate::exit(code)
    }
}

handler! {
    /// `set_tid_address(tidptr)`: returns the thread id. Shortcut: the address
    /// is ignored (it only matters when a thread exits and others wait on it).
    pub fn set_tid_address(_ctx) -> SysResult {
        Ok(PID)
    }
}

handler! {
    /// `sched_getaffinity(pid, len, mask)`: the program may run on CPU 0 only.
    /// Returns the number of mask bytes written, like the raw Linux syscall.
    pub fn sched_getaffinity_one_cpu(ctx, _pid: i32, len: usize, mask: UserPtr<u64>) -> SysResult {
        if len < 8 {
            return Err(Errno::EINVAL);
        }
        mask.write(ctx, 1)?;
        Ok(8)
    }
}

handler! {
    /// `getpid()`, `gettid()`: always [`PID`].
    pub fn getpid(_ctx) -> SysResult {
        Ok(PID)
    }
}

handler! {
    /// `getuid()`, `geteuid()`, `getgid()`, `getegid()`: always 0. Shortcut:
    /// the program runs as root.
    pub fn getuid_root(_ctx) -> SysResult {
        Ok(0)
    }
}

/// `struct utsname`: six NUL-terminated `char[65]` fields.
pub type Utsname = [[u8; 65]; 6];

handler! {
    /// `uname(buf)`: `Linux purebin 6.1.0-purebin #1 aarch64`, domain `(none)`.
    /// Shortcut: fixed strings; `release` is plausible for glibc/musl version
    /// checks.
    pub fn uname(ctx, buf: UserPtr<Utsname>) -> SysResult {
        const FIELDS: [&[u8]; 6] = [b"Linux", b"purebin", b"6.1.0-purebin", b"#1", b"aarch64", b"(none)"];
        let mut u: Utsname = [[0; 65]; 6];
        for (field, value) in u.iter_mut().zip(FIELDS) {
            field[..value.len()].copy_from_slice(value);
        }
        buf.write(ctx, u)?;
        Ok(0)
    }
}
