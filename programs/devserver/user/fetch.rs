//! A tiny HTTP client: GET http://127.0.0.1:<port><path> (default 8080 and
//! "/") and print the status line and the body (not the other headers:
//! Date changes).

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_void};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[repr(C)]
struct in_addr {
    s_addr: u32,
}

#[repr(C)]
struct sockaddr_in {
    sin_family: u16,
    sin_port: u16,
    sin_addr: in_addr,
    sin_zero: [u8; 8],
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn __errno_location() -> *mut c_int;
    fn atoi(s: *const c_char) -> c_int;
    fn printf(format: *const c_char, ...) -> c_int;
    fn snprintf(s: *mut c_char, n: usize, format: *const c_char, ...) -> c_int;
    fn strerror(e: c_int) -> *const c_char;
    fn strstr(s: *const c_char, find: *const c_char) -> *mut c_char;
    fn strlen(s: *const c_char) -> usize;
    fn socket(domain: c_int, ty: c_int, protocol: c_int) -> c_int;
    fn connect(fd: c_int, addr: *const sockaddr_in, len: u32) -> c_int;
    fn inet_pton(af: c_int, src: *const c_char, dst: *mut c_void) -> c_int;
    fn htons(n: u16) -> u16;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
}

const AF_INET: c_int = 2;
const SOCK_STREAM: c_int = 1;

const BUF_SIZE: usize = 65536;
static mut BUF: [c_char; BUF_SIZE] = [0; BUF_SIZE];

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        let port = if argc > 1 { atoi(*argv.add(1)) } else { 8080 };
        let path = if argc > 2 {
            *argv.add(2)
        } else {
            c"/".as_ptr()
        };
        let fd = socket(AF_INET, SOCK_STREAM, 0);
        let mut a = sockaddr_in {
            sin_family: AF_INET as u16,
            sin_port: htons(port as u16),
            sin_addr: in_addr { s_addr: 0 },
            sin_zero: [0; 8],
        };
        inet_pton(AF_INET, c"127.0.0.1".as_ptr(), (&raw mut a.sin_addr).cast());
        if connect(fd, &a, size_of::<sockaddr_in>() as u32) < 0 {
            printf(
                c"fetch: connect: %s\n".as_ptr(),
                strerror(*__errno_location()),
            );
            return 1;
        }
        let mut req = [0 as c_char; 512];
        let req_len = snprintf(
            req.as_mut_ptr(),
            req.len(),
            c"GET %s HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n".as_ptr(),
            path,
        );
        write(fd, req.as_ptr().cast(), req_len as usize);
        let buf = (&raw mut BUF).cast::<c_char>();
        let mut len: usize = 0;
        loop {
            // until the server closes
            let n = read(fd, buf.add(len).cast(), BUF_SIZE - 1 - len);
            if n <= 0 {
                break;
            }
            len += n as usize;
        }
        *buf.add(len) = 0;
        let eol = strstr(buf, c"\r\n".as_ptr());
        let mut body = strstr(buf, c"\r\n\r\n".as_ptr());
        if eol.is_null() || body.is_null() {
            printf(c"fetch: bad response (%zu bytes)\n".as_ptr(), len);
            return 1;
        }
        body = body.add(4);
        let body_len = strlen(body);
        printf(
            c"fetch: %.*s: %s%s".as_ptr(),
            eol.offset_from(buf) as c_int,
            buf,
            body,
            if body_len > 0 && *body.add(body_len - 1) == b'\n' as c_char {
                c"".as_ptr()
            } else {
                c"\n".as_ptr()
            },
        );
        0
    }
}
