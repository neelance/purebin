//! Goes to /src and starts the reader there (posix_spawn: vfork + exec),
//! then waits for it. It reads nothing of /src itself.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_void};
use core::ptr::null;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[allow(non_camel_case_types)]
type pid_t = c_int;

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn printf(format: *const c_char, ...) -> c_int;
    fn perror(s: *const c_char);
    fn chdir(path: *const c_char) -> c_int;
    fn strerror(errnum: c_int) -> *const c_char;
    fn posix_spawn(
        pid: *mut pid_t,
        path: *const c_char,
        file_actions: *const c_void,
        attrp: *const c_void,
        argv: *const *const c_char,
        envp: *const *const c_char,
    ) -> c_int;
    fn waitpid(pid: pid_t, status: *mut c_int, options: c_int) -> pid_t;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        if chdir(c"/src".as_ptr()) != 0 {
            perror(c"chdir".as_ptr());
            return 1;
        }
        let argv = [c"reader".as_ptr(), null()];
        let envp: [*const c_char; 1] = [null()];
        let mut pid: pid_t = 0;
        let r = posix_spawn(
            &mut pid,
            c"/usr/bin/reader".as_ptr(),
            null(),
            null(),
            argv.as_ptr(),
            envp.as_ptr(),
        );
        if r != 0 {
            printf(c"posix_spawn: %s\n".as_ptr(), strerror(r));
            return 1;
        }
        let mut st: c_int = 0;
        waitpid(pid, &mut st, 0);
        // WEXITSTATUS
        printf(
            c"parent: reader exited with %d\n".as_ptr(),
            (st >> 8) & 0xff,
        );
        0
    }
}
