//! Prints system information: uname, working directory, date, ids, whether
//! the kernel gave it a vDSO.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_ulong};
use core::ptr::null_mut;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

/// `struct utsname` (musl's sys/utsname.h).
#[repr(C)]
struct utsname {
    sysname: [c_char; 65],
    nodename: [c_char; 65],
    release: [c_char; 65],
    version: [c_char; 65],
    machine: [c_char; 65],
    domainname: [c_char; 65],
}

/// `struct tm`, only pointed at.
#[repr(C)]
struct tm {
    _private: [u8; 0],
}

#[allow(non_camel_case_types)]
type time_t = i64;

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn printf(format: *const c_char, ...) -> c_int;
    fn perror(s: *const c_char);
    fn uname(u: *mut utsname) -> c_int;
    fn getcwd(buf: *mut c_char, size: usize) -> *mut c_char;
    fn time(t: *mut time_t) -> time_t;
    fn localtime(t: *const time_t) -> *mut tm;
    fn strftime(s: *mut c_char, max: usize, format: *const c_char, tm: *const tm) -> usize;
    fn getpid() -> c_int;
    fn getuid() -> u32;
    fn getgid() -> u32;
    fn getauxval(t: c_ulong) -> c_ulong;
}

const AT_SYSINFO_EHDR: c_ulong = 33;

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let mut u = core::mem::MaybeUninit::<utsname>::uninit();
        if uname(u.as_mut_ptr()) != 0 {
            perror(c"uname".as_ptr());
            return 1;
        }
        let u = u.as_ptr();
        printf(c"sysname:  %s\n".as_ptr(), (*u).sysname.as_ptr());
        printf(c"nodename: %s\n".as_ptr(), (*u).nodename.as_ptr());
        printf(c"release:  %s\n".as_ptr(), (*u).release.as_ptr());
        printf(c"machine:  %s\n".as_ptr(), (*u).machine.as_ptr());

        let mut cwd = [0 as c_char; 256];
        if getcwd(cwd.as_mut_ptr(), cwd.len()).is_null() {
            perror(c"getcwd".as_ptr());
            return 1;
        }
        printf(c"cwd:      %s\n".as_ptr(), cwd.as_ptr());

        let now = time(null_mut());
        let mut date = [0 as c_char; 64];
        strftime(
            date.as_mut_ptr(),
            date.len(),
            c"%Y-%m-%d %H:%M %Z".as_ptr(),
            localtime(&now),
        );
        printf(c"date:     %s\n".as_ptr(), date.as_ptr());

        printf(
            c"pid: %d, uid: %d, gid: %d\n".as_ptr(),
            getpid(),
            getuid() as c_int,
            getgid() as c_int,
        );
        let vdso = if getauxval(AT_SYSINFO_EHDR) != 0 {
            c"mapped".as_ptr()
        } else {
            c"none".as_ptr()
        };
        printf(c"vdso:     %s\n".as_ptr(), vdso);
        0
    }
}
