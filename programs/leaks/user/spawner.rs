//! Starts itself as a child (posix_spawn: vfork, then execve) 100 times,
//! waiting for each; calls sync() after the 10th and the 100th, which the
//! harness answers by measuring the kernel's memory. The child exits at once.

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
    static environ: *const *const c_char;
    fn abort() -> !;
    fn strcmp(a: *const c_char, b: *const c_char) -> c_int;
    fn posix_spawn(
        pid: *mut pid_t,
        path: *const c_char,
        file_actions: *const c_void,
        attrp: *const c_void,
        argv: *const *const c_char,
        envp: *const *const c_char,
    ) -> c_int;
    fn waitpid(pid: pid_t, status: *mut c_int, options: c_int) -> pid_t;
    fn sync();
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        if argc > 1 && strcmp(*argv.add(1), c"child".as_ptr()) == 0 {
            return 0;
        }
        for i in 1..=100 {
            let mut pid: pid_t = 0;
            let args = [c"spawner".as_ptr(), c"child".as_ptr(), null()];
            if posix_spawn(
                &mut pid,
                c"/bin/spawner".as_ptr(),
                null(),
                null(),
                args.as_ptr(),
                environ,
            ) != 0
            {
                return 1;
            }
            let mut status: c_int = 0;
            if waitpid(pid, &mut status, 0) != pid || status != 0 {
                return 2;
            }
            if i == 10 || i == 100 {
                sync();
            }
        }
        0
    }
}
