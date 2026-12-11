//! The second step: `size /dir/name.h` writes /name.size, the size of
//! the header gen wrote and its first field.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

/// musl's `FILE`, opaque.
#[repr(C)]
struct FILE {
    _private: [u8; 0],
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn perror(s: *const c_char);
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE;
    fn fread(ptr: *mut u8, size: usize, n: usize, f: *mut FILE) -> usize;
    fn fclose(f: *mut FILE) -> c_int;
    fn fprintf(f: *mut FILE, format: *const c_char, ...) -> c_int;
    fn snprintf(s: *mut c_char, n: usize, format: *const c_char, ...) -> c_int;
    fn strlen(s: *const c_char) -> usize;
    fn strrchr(s: *const c_char, c: c_int) -> *const c_char;
    fn strstr(haystack: *const c_char, needle: *const c_char) -> *const c_char;
    fn strcspn(s: *const c_char, reject: *const c_char) -> usize;
}

static mut S: [c_char; 1 << 16] = [0; 1 << 16];

#[unsafe(no_mangle)]
unsafe extern "C" fn main(_argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        let s = (&raw mut S).cast::<c_char>();
        let path = *argv.add(1);
        let f = fopen(path, c"r".as_ptr());
        if f.is_null() {
            perror(path);
            return 1;
        }
        let n = fread(s.cast(), 1, (1 << 16) - 1, f);
        fclose(f);
        *s.add(n) = 0;
        // name: the last component without ".h".
        let base = strrchr(path, c_int::from(b'/'));
        let base = if base.is_null() { path } else { base.add(1) };
        let mut name = [0 as c_char; 256];
        snprintf(
            name.as_mut_ptr(),
            name.len(),
            c"%.*s".as_ptr(),
            (strlen(base) - 2) as c_int,
            base,
        );
        // field: what follows "// FIELD " up to the end of its line.
        let mut field = [0 as c_char; 256];
        field[0] = b'-' as c_char;
        let mut at = strstr(s, c"// FIELD ".as_ptr());
        if !at.is_null() {
            at = at.add(strlen(c"// FIELD ".as_ptr()));
            snprintf(
                field.as_mut_ptr(),
                field.len(),
                c"%.*s".as_ptr(),
                strcspn(at, c"\n".as_ptr()) as c_int,
                at,
            );
        }
        let mut out = [0 as c_char; 300];
        snprintf(
            out.as_mut_ptr(),
            out.len(),
            c"/%s.size".as_ptr(),
            name.as_ptr(),
        );
        let o = fopen(out.as_ptr(), c"w".as_ptr());
        fprintf(
            o,
            c"%zu bytes, first field %s\n".as_ptr(),
            n,
            field.as_ptr(),
        );
        fclose(o);
        0
    }
}
