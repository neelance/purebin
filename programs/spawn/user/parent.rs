//! Starts a child with posix_spawn (vfork + exec), its stdout a pipe;
//! reads what it wrote, waits for it. Then an exec the harness refuses,
//! and fork: the child changes its copy of memory, talks with the parent
//! over a socketpair, then execs; the parent waits with waitid. An orphan,
//! which a later child must not take for its own. Last, a SIGCHLD handler
//! that writes to a pipe (as libuv's does): a forked child killed, the
//! parent's read of that pipe answered by the handler. And a forked child
//! that crashes: killed by SIGSEGV, the parent goes on.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_ulong, c_void};
use core::ptr::{null, null_mut, read_volatile, write_volatile};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[repr(C)]
struct FILE {
    _private: [u8; 0],
}

/// musl's `posix_spawn_file_actions_t` (80 bytes on 64-bit).
#[repr(C)]
struct posix_spawn_file_actions_t {
    __pad0: [c_int; 2],
    __actions: *mut c_void,
    __pad: [c_int; 16],
}

/// musl's `posix_spawnattr_t` (336 bytes on 64-bit), only passed as NULL.
#[repr(C)]
struct posix_spawnattr_t {
    _private: [u8; 0],
}

/// musl's `siginfo_t` (128 bytes), with the fields of `SIGCHLD`.
#[repr(C, align(8))]
struct siginfo_t {
    si_signo: c_int,
    si_errno: c_int,
    si_code: c_int,
    __pad: c_int,
    si_pid: c_int,
    si_uid: u32,
    si_status: c_int,
    __rest: [u8; 100],
}

/// musl's `struct sigaction`: `sigset_t` is 128 bytes.
#[repr(C)]
struct sigaction {
    sa_handler: Option<unsafe extern "C" fn(c_int)>,
    sa_mask: [c_ulong; 16],
    sa_flags: c_int,
    sa_restorer: Option<unsafe extern "C" fn()>,
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    static mut stdout: *mut FILE;
    fn printf(format: *const c_char, ...) -> c_int;
    fn fflush(f: *mut FILE) -> c_int;
    fn perror(s: *const c_char);
    fn strerror(e: c_int) -> *const c_char;
    fn strcmp(a: *const c_char, b: *const c_char) -> c_int;
    fn __errno_location() -> *mut c_int;
    fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
    fn socketpair(domain: c_int, r#type: c_int, protocol: c_int, sv: *mut c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_char, n: usize) -> isize;
    fn write(fd: c_int, buf: *const c_char, n: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn getpid() -> c_int;
    fn fork() -> c_int;
    fn execve(path: *const c_char, argv: *const *const c_char, envp: *const *const c_char)
    -> c_int;
    fn _exit(code: c_int) -> !;
    fn kill(pid: c_int, sig: c_int) -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn waitid(idtype: c_int, id: c_int, info: *mut siginfo_t, options: c_int) -> c_int;
    fn sigaction(sig: c_int, act: *const sigaction, old: *mut sigaction) -> c_int;
    fn posix_spawn_file_actions_init(fa: *mut posix_spawn_file_actions_t) -> c_int;
    fn posix_spawn_file_actions_adddup2(
        fa: *mut posix_spawn_file_actions_t,
        fd: c_int,
        newfd: c_int,
    ) -> c_int;
    fn posix_spawn(
        pid: *mut c_int,
        path: *const c_char,
        fa: *const posix_spawn_file_actions_t,
        attr: *const posix_spawnattr_t,
        argv: *const *const c_char,
        envp: *const *const c_char,
    ) -> c_int;
}

const O_CLOEXEC: c_int = 0o2000000;
const AF_UNIX: c_int = 1;
const SOCK_STREAM: c_int = 1;
const SOCK_CLOEXEC: c_int = O_CLOEXEC;
const ECHILD: c_int = 10;
const SIGKILL: c_int = 9;
const SIGCHLD: c_int = 17;
const SA_RESTART: c_int = 0x10000000;
const P_ALL: c_int = 0;
const P_PID: c_int = 1;
const WNOHANG: c_int = 1;
const WEXITED: c_int = 4;
const WNOWAIT: c_int = 0x1000000;
const CLD_EXITED: c_int = 1;

fn errno() -> c_int {
    unsafe { *__errno_location() }
}

// The macros of <sys/wait.h>.
fn wexitstatus(s: c_int) -> c_int {
    (s & 0xff00) >> 8
}
fn wtermsig(s: c_int) -> c_int {
    s & 0x7f
}
fn wifexited(s: c_int) -> c_int {
    c_int::from(wtermsig(s) == 0)
}
fn wifsignaled(s: c_int) -> c_int {
    c_int::from(((s & 0xffff) as u32).wrapping_sub(1) < 0xff)
}

static mut SIGPIPE: [c_int; 2] = [0; 2];
static mut SIGCHLD_COUNT: c_int = 0;

unsafe extern "C" fn on_sigchld(sig: c_int) {
    unsafe {
        write_volatile(
            &raw mut SIGCHLD_COUNT,
            read_volatile(&raw const SIGCHLD_COUNT) + 1,
        );
        let c = sig as c_char;
        write(SIGPIPE[1], &c, 1);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let mut p = [0 as c_int; 2];
        if pipe2(p.as_mut_ptr(), O_CLOEXEC) != 0 {
            perror(c"pipe2".as_ptr());
            return 1;
        }
        let mut fa = core::mem::MaybeUninit::<posix_spawn_file_actions_t>::uninit();
        posix_spawn_file_actions_init(fa.as_mut_ptr());
        posix_spawn_file_actions_adddup2(fa.as_mut_ptr(), p[1], 1);
        let argv = [c"child".as_ptr(), c"hello from the parent".as_ptr(), null()];
        let envp = [c"GREETING=hi".as_ptr(), null()];
        let mut pid: c_int = 0;
        let mut r = posix_spawn(
            &mut pid,
            c"/usr/bin/child".as_ptr(),
            fa.as_ptr(),
            null(),
            argv.as_ptr(),
            envp.as_ptr(),
        );
        if r != 0 {
            printf(c"posix_spawn: %s\n".as_ptr(), strerror(r));
            return 1;
        }
        close(p[1]);
        printf(
            c"parent %d started child %d (its parent: me? %s)\n".as_ptr(),
            getpid(),
            pid,
            if pid != getpid() {
                c"yes".as_ptr()
            } else {
                c"no".as_ptr()
            },
        );
        let mut buf = [0 as c_char; 256];
        let mut n: usize = 0;
        let mut got: isize;
        loop {
            got = read(p[0], buf.as_mut_ptr().add(n), buf.len() - 1 - n);
            if got <= 0 {
                break;
            }
            n += got as usize;
        }
        buf[n] = 0;
        printf(c"child wrote: %s".as_ptr(), buf.as_ptr());
        let mut st: c_int = 0;
        let mut w = waitpid(pid, &mut st, 0);
        printf(
            c"waitpid: %s, exited %d, code %d\n".as_ptr(),
            if w == pid {
                c"that child".as_ptr()
            } else {
                c"other".as_ptr()
            },
            wifexited(st),
            wexitstatus(st),
        );
        printf(
            c"waitpid again: %s\n".as_ptr(),
            if waitpid(-1, &mut st, 0) < 0 && errno() == ECHILD {
                c"ECHILD".as_ptr()
            } else {
                c"?".as_ptr()
            },
        );

        r = posix_spawn(
            &mut pid,
            c"/usr/bin/nope".as_ptr(),
            null(),
            null(),
            argv.as_ptr(),
            envp.as_ptr(),
        );
        printf(c"posix_spawn /usr/bin/nope: %s\n".as_ptr(), strerror(r));

        static mut SHARED: c_int = 1;
        let mut sv = [0 as c_int; 2];
        if socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sv.as_mut_ptr()) != 0 {
            perror(c"socketpair".as_ptr());
            return 1;
        }
        fflush(stdout);
        pid = fork();
        if pid < 0 {
            perror(c"fork".as_ptr());
            return 1;
        }
        if pid == 0 {
            write_volatile(&raw mut SHARED, 2);
            let mut ping = [0 as c_char; 5];
            if read(sv[1], ping.as_mut_ptr(), 4) == 4
                && strcmp(ping.as_ptr(), c"ping".as_ptr()) == 0
            {
                write(sv[1], c"pong".as_ptr(), 4);
            }
            let fargv = [
                c"child".as_ptr(),
                if read_volatile(&raw const SHARED) == 2 {
                    c"forked, my copy changed".as_ptr()
                } else {
                    c"?".as_ptr()
                },
                null(),
            ];
            execve(c"/usr/bin/child".as_ptr(), fargv.as_ptr(), envp.as_ptr());
            _exit(127);
        }
        close(sv[1]);
        write(sv[0], c"ping".as_ptr(), 4);
        let mut pong = [0 as c_char; 8];
        n = 0;
        // To end of file: the child exec'd (cloexec).
        loop {
            got = read(sv[0], pong.as_mut_ptr().add(n), pong.len() - 1 - n);
            if got <= 0 {
                break;
            }
            n += got as usize;
        }
        printf(
            c"socketpair: the child answered %s\n".as_ptr(),
            pong.as_ptr(),
        );
        let mut info = core::mem::MaybeUninit::<siginfo_t>::uninit();
        let infop = info.as_mut_ptr();
        if waitid(P_PID, pid, infop, WEXITED | WNOWAIT) != 0 {
            perror(c"waitid".as_ptr());
            return 1;
        }
        printf(
            c"waitid (WNOWAIT): pid %s, %s, code %d\n".as_ptr(),
            if (*infop).si_pid == pid {
                c"that child".as_ptr()
            } else {
                c"other".as_ptr()
            },
            if (*infop).si_code == CLD_EXITED {
                c"exited".as_ptr()
            } else {
                c"?".as_ptr()
            },
            (*infop).si_status,
        );
        if waitid(P_ALL, 0, infop, WEXITED) != 0 {
            perror(c"waitid".as_ptr());
            return 1;
        }
        printf(
            c"waitid: reaped %s; again: %s\n".as_ptr(),
            if (*infop).si_pid == pid {
                c"it".as_ptr()
            } else {
                c"other".as_ptr()
            },
            if waitid(P_ALL, 0, infop, WEXITED) < 0 && errno() == ECHILD {
                c"ECHILD".as_ptr()
            } else {
                c"?".as_ptr()
            },
        );
        printf(
            c"fork: my copy is still %d\n".as_ptr(),
            read_volatile(&raw const SHARED),
        );

        // An orphan: a child forks a grandchild and exits unreaped. Once
        // reaped, the child's process may be reused by the next fork,
        // which must not see the grandchild as its own.
        let mut hold: [c_int; 2] = [0; 2];
        if pipe2(hold.as_mut_ptr(), 0) != 0 {
            perror(c"pipe2".as_ptr());
            return 1;
        }
        pid = fork();
        if pid == 0 {
            if fork() == 0 {
                // Waits until the parent closes its end, then ends unreaped.
                close(hold[1]);
                let mut c: c_char = 0;
                read(hold[0], &mut c, 1);
                _exit(0);
            }
            _exit(0);
        }
        waitpid(pid, &mut st, 0);
        pid = fork();
        if pid == 0 {
            let r = waitpid(-1, &mut st, WNOHANG);
            _exit(if r < 0 && errno() == ECHILD { 0 } else { 1 });
        }
        waitpid(pid, &mut st, 0);
        printf(
            c"a later child sees an orphan as its own: %s\n".as_ptr(),
            if wexitstatus(st) == 0 { c"no".as_ptr() } else { c"yes".as_ptr() },
        );
        close(hold[0]);
        close(hold[1]);

        if pipe2((&raw mut SIGPIPE).cast(), O_CLOEXEC) != 0 {
            perror(c"pipe2".as_ptr());
            return 1;
        }
        let mut sa: sigaction = core::mem::zeroed();
        sa.sa_handler = Some(on_sigchld);
        sa.sa_flags = SA_RESTART;
        if sigaction(SIGCHLD, &sa, null_mut()) != 0 {
            perror(c"sigaction".as_ptr());
            return 1;
        }
        pid = fork();
        if pid < 0 {
            perror(c"fork".as_ptr());
            return 1;
        }
        if pid == 0 {
            let mut c: c_char = 0;
            read(SIGPIPE[0], &mut c, 1); // nothing comes: it waits to be killed
            _exit(0);
        }
        if kill(pid, SIGKILL) != 0 {
            perror(c"kill".as_ptr());
            return 1;
        }
        let mut c: c_char = 0;
        if read(SIGPIPE[0], &mut c, 1) != 1 {
            perror(c"read".as_ptr());
            return 1;
        }
        printf(
            c"kill: the handler ran %d time(s), wrote signal %d\n".as_ptr(),
            read_volatile(&raw const SIGCHLD_COUNT),
            c_int::from(c),
        );
        w = waitpid(pid, &mut st, 0);
        printf(
            c"waitpid: %s, killed %d, signal %d\n".as_ptr(),
            if w == pid {
                c"that child".as_ptr()
            } else {
                c"other".as_ptr()
            },
            wifsignaled(st),
            wtermsig(st),
        );

        pid = fork();
        if pid < 0 {
            perror(c"fork".as_ptr());
            return 1;
        }
        if pid == 0 {
            // A crash: a write to address 0.
            #[cfg(target_arch = "aarch64")]
            core::arch::asm!("str {v:w}, [{p}]", v = in(reg) 1, p = in(reg) 0usize);
            #[cfg(target_arch = "x86_64")]
            core::arch::asm!("mov dword ptr [{p}], {v:e}", v = in(reg) 1, p = in(reg) 0usize);
            _exit(0);
        }
        w = waitpid(pid, &mut st, 0);
        printf(
            c"a child that crashed: %s, killed %d, signal %d\n".as_ptr(),
            if w == pid {
                c"that child".as_ptr()
            } else {
                c"other".as_ptr()
            },
            wifsignaled(st),
            wtermsig(st),
        );
        0
    }
}

const _: () = assert!(size_of::<posix_spawn_file_actions_t>() == 80);
const _: () = assert!(size_of::<siginfo_t>() == 128);
const _: () = assert!(size_of::<sigaction>() == 152);
