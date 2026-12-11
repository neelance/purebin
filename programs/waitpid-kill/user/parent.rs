//! Starts the writer (posix_spawn: vfork + exec) and waits for it: how
//! did it end?

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_void};
use core::ptr::{null, null_mut};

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
    fn strerror(e: c_int) -> *const c_char;
    fn posix_spawn(
        pid: *mut pid_t,
        path: *const c_char,
        file_actions: *const c_void,
        attr: *const c_void,
        argv: *const *mut c_char,
        envp: *const *mut c_char,
    ) -> c_int;
    fn waitpid(pid: pid_t, status: *mut c_int, options: c_int) -> pid_t;
}

#[allow(non_snake_case)]
fn WIFEXITED(s: c_int) -> bool {
    s & 0x7f == 0
}

#[allow(non_snake_case)]
fn WEXITSTATUS(s: c_int) -> c_int {
    (s & 0xff00) >> 8
}

#[allow(non_snake_case)]
fn WIFSIGNALED(s: c_int) -> bool {
    ((s & 0xffff) as u32).wrapping_sub(1) < 0xff
}

#[allow(non_snake_case)]
fn WTERMSIG(s: c_int) -> c_int {
    s & 0x7f
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let argv = [c"writer".as_ptr().cast_mut(), null_mut()];
        let envp: [*mut c_char; 1] = [null_mut()];
        let mut pid: pid_t = 0;
        let r = posix_spawn(
            &mut pid,
            c"/usr/bin/writer".as_ptr(),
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
        if waitpid(pid, &mut st, 0) != pid {
            perror(c"waitpid".as_ptr());
            return 1;
        }
        if WIFEXITED(st) {
            printf(c"parent: writer exited with %d\n".as_ptr(), WEXITSTATUS(st));
        }
        if WIFSIGNALED(st) {
            printf(
                c"parent: writer was killed (signal %d)\n".as_ptr(),
                WTERMSIG(st),
            );
        }
        0
    }
}
