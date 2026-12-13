//! Typed syscall arguments.
//!
//! A raw handler gets the six argument registers as `[u64; 6]`. The
//! [`handler!`](crate::handler) macro lets a handler declare what they mean
//! instead, so it documents itself and can't mix up a pointer and a length:
//!
//! ```ignore
//! purebin_machine::handler! {
//!     /// `write(fd, buf, count)`
//!     pub fn write(ctx, fd: FdNum, buf: UserPtr<u8>, count: usize) -> SysResult {
//!         if fd.0 != 1 { return Err(Errno::EBADF); }
//!         purebin_machine::uart::write_bytes(&buf.to_vec(ctx, count)?);
//!         Ok(count as u64)
//!     }
//! }
//! ```
//!
//! Arguments are taken from the syscall's argument registers in order
//! (x0, x1, ... on AArch64; rdi, rsi, ... on x86_64). The result is an ordinary
//! `fn(&mut Ctx, [u64; 6]) -> SysResult`, registered with `p.syscall` as usual.
//!
//! A subsystem's handler takes its instance first, `fn read(this: &Fds, ctx,
//! fd: FdNum, ...)`; the macro also gives the subsystem a method of the
//! same name, with the same docs, that binds the handler to the instance:
//! `fds.read()` is `move |ctx, args| read(fds, ctx, args)`.

use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::fmt;
use core::marker::PhantomData;
use core::sync::atomic::Ordering::{Acquire, Release};

use crate::cores::{self, MAX_CORES};
use crate::mmu;
use crate::syscall::{Ctx, Errno};

/// Converts one argument register into a typed value.
pub trait FromArg {
    fn from_arg(raw: u64) -> Self;
}

impl FromArg for u64 {
    fn from_arg(raw: u64) -> Self {
        raw
    }
}

impl FromArg for usize {
    fn from_arg(raw: u64) -> Self {
        raw as usize
    }
}

impl FromArg for i64 {
    fn from_arg(raw: u64) -> Self {
        raw as i64
    }
}

/// The low 32 bits, like a C `unsigned int` argument.
impl FromArg for u32 {
    fn from_arg(raw: u64) -> Self {
        raw as u32
    }
}

/// The low 32 bits, like a C `int` argument.
impl FromArg for i32 {
    fn from_arg(raw: u64) -> Self {
        raw as i32
    }
}

/// A file descriptor argument (a C `int`). `AT_FDCWD` (-100) and other
/// negative values are kept as they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FdNum(pub i32);

impl FdNum {
    /// "The current directory" for the `*at` syscalls.
    pub const AT_FDCWD: FdNum = FdNum(-100);

    /// As a table index. Negative descriptors become huge numbers, which
    /// are `EBADF`.
    pub fn raw(self) -> u64 {
        self.0 as i64 as u64
    }
}

impl FromArg for FdNum {
    fn from_arg(raw: u64) -> Self {
        FdNum(raw as i32)
    }
}

/// A pointer into program memory to a `T` (or to the first of several).
/// All access is checked: unmapped memory gives `EFAULT`.
pub struct UserPtr<T> {
    addr: u64,
    _type: PhantomData<fn() -> T>,
}

impl<T> Clone for UserPtr<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for UserPtr<T> {}

impl<T> fmt::Debug for UserPtr<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "UserPtr({:#x})", self.addr)
    }
}

impl<T> FromArg for UserPtr<T> {
    fn from_arg(raw: u64) -> Self {
        UserPtr::new(raw)
    }
}

impl<T> UserPtr<T> {
    pub fn new(addr: u64) -> Self {
        UserPtr {
            addr,
            _type: PhantomData,
        }
    }

    pub fn addr(self) -> u64 {
        self.addr
    }

    /// True for NULL, which many syscalls use for "not given".
    pub fn is_null(self) -> bool {
        self.addr == 0
    }

    /// The pointer `n` elements further on.
    #[allow(clippy::should_implement_trait)] // named as `<*const T>::add`
    pub fn add(self, n: usize) -> Self {
        UserPtr::new(self.addr.wrapping_add((n * size_of::<T>()) as u64))
    }
}

/// A type that any bytes are a valid value of: integers, arrays of them,
/// `#[repr(C)]` structs of those. What program memory holds can be read as
/// one ([`UserPtr::read`]); a `bool`, an enum or a reference can't, as a
/// program may put any bytes there.
///
/// # Safety
///
/// Every bit pattern of `size_of::<Self>()` bytes is a valid `Self`.
pub unsafe trait Plain: Copy {}

macro_rules! plain {
    ($($t:ty),*) => { $(
        // SAFETY: an integer: any bits are a value.
        unsafe impl Plain for $t {}
    )* };
}
plain!(u8, u16, u32, u64, usize, i8, i16, i32, i64, isize);
// SAFETY: elements of which any bits are valid, without padding between.
unsafe impl<T: Plain, const N: usize> Plain for [T; N] {}

impl<T: Plain> UserPtr<T> {
    /// Reads the value (e.g. a `#[repr(C)]` struct).
    pub fn read(self, ctx: &Ctx<'_>) -> Result<T, Errno> {
        ctx.read_user(self.addr)
    }

    /// Writes the value.
    pub fn write(self, ctx: &mut Ctx<'_>, value: T) -> Result<(), Errno> {
        ctx.write_user(self.addr, value)
    }
}

/// The most bytes a syscall moves between a program and a file at once
/// ([`UserPtr::fill_from`], [`UserPtr::drain_to`]), through the core's
/// buffer.
pub const CHUNK: usize = 64 << 10;

/// Each core's buffer for [`CHUNK`]s, and whether it's in use.
struct Scratch(UnsafeCell<[[u8; CHUNK]; MAX_CORES]>);
// SAFETY: each core uses only its own entry, one use at a time
// (`PerCore::scratch_busy`).
unsafe impl Sync for Scratch {}
static SCRATCH: Scratch = Scratch(UnsafeCell::new([[0; CHUNK]; MAX_CORES]));

/// Runs `f` with the calling core's [`CHUNK`] buffer.
fn with_scratch<R>(f: impl FnOnce(&mut [u8; CHUNK]) -> R) -> R {
    let me = cores::index();
    assert!(
        !cores::of(me).scratch_busy.swap(true, Acquire),
        "the syscall buffer used twice at once (kernel bug)"
    );
    // SAFETY: the calling core's entry, marked busy just above: no other
    // reference to it exists until it's let go of below.
    let r = f(unsafe { &mut (*SCRATCH.0.get())[me] });
    cores::of(me).scratch_busy.store(false, Release);
    r
}

impl UserPtr<u8> {
    /// `EFAULT` for `count` bytes from here that reach past the program's
    /// addresses, as Linux's `access_ok`: found before any is moved.
    fn check_range(self, count: usize) -> Result<(), Errno> {
        match (self.addr as usize).checked_add(count) {
            Some(end) if end <= mmu::VA_LIMIT => Ok(()),
            _ => Err(Errno::EFAULT),
        }
    }

    /// The `len` bytes starting here, copied.
    pub fn to_vec(self, ctx: &Ctx<'_>, len: usize) -> Result<Vec<u8>, Errno> {
        ctx.user_vec(self.addr, len)
    }

    /// Copies the bytes starting here into `out`.
    pub fn read_into(self, ctx: &Ctx<'_>, out: &mut [u8]) -> Result<(), Errno> {
        ctx.read_user_bytes(self.addr, out)
    }

    /// Copies `data` to here.
    pub fn write_from(self, ctx: &mut Ctx<'_>, data: &[u8]) -> Result<(), Errno> {
        ctx.write_user_bytes(self.addr, data)
    }

    /// A NUL-terminated string, without the NUL, copied. Longer than `max`
    /// bytes is `ENAMETOOLONG`.
    pub fn cstr(self, ctx: &Ctx<'_>, max: usize) -> Result<Vec<u8>, Errno> {
        ctx.user_cstr(self.addr, max)
    }

    /// Fills up to `count` bytes here with what `read` puts in the kernel
    /// buffer it's given, a [`CHUNK`] at a time, as `read(2)` does: it
    /// stops at a short chunk, an error or bad memory after some bytes
    /// (then returns those), and returns the first chunk's error. Each
    /// call sees a buffer of the kernel's, so `read` may be any file's.
    pub fn fill_from(
        self,
        ctx: &mut Ctx<'_>,
        count: usize,
        mut read: impl FnMut(&mut Ctx<'_>, &mut [u8]) -> Result<usize, Errno>,
    ) -> Result<usize, Errno> {
        self.check_range(count)?;
        with_scratch(|buf| {
            let mut done = 0;
            while done < count {
                let want = (count - done).min(CHUNK);
                let got = match read(ctx, &mut buf[..want]) {
                    Ok(n) => n.min(want),
                    Err(e) if done == 0 => return Err(e),
                    Err(_) => break,
                };
                match ctx.write_user_bytes(self.addr + done as u64, &buf[..got]) {
                    Err(e) if done == 0 => return Err(e),
                    Err(_) => break,
                    Ok(()) => {}
                }
                done += got;
                if got < want {
                    break;
                }
            }
            Ok(done)
        })
    }

    /// Gives up to `count` bytes from here to `write`, a [`CHUNK`] at a
    /// time in a kernel buffer, as `write(2)` does: it stops at a chunk
    /// not taken whole, an error or bad memory after some bytes (then
    /// returns those), and returns the first chunk's error.
    pub fn drain_to(
        self,
        ctx: &mut Ctx<'_>,
        count: usize,
        mut write: impl FnMut(&mut Ctx<'_>, &[u8]) -> Result<usize, Errno>,
    ) -> Result<usize, Errno> {
        self.check_range(count)?;
        with_scratch(|buf| {
            let mut done = 0;
            while done < count {
                let want = (count - done).min(CHUNK);
                match ctx.read_user_bytes(self.addr + done as u64, &mut buf[..want]) {
                    Err(e) if done == 0 => return Err(e),
                    Err(_) => break,
                    Ok(()) => {}
                }
                let took = match write(ctx, &buf[..want]) {
                    Ok(n) => n.min(want),
                    Err(e) if done == 0 => return Err(e),
                    Err(_) => break,
                };
                done += took;
                if took < want {
                    break;
                }
            }
            Ok(done)
        })
    }
}

/// Defines a syscall handler with typed arguments ([module docs](self)).
///
/// The first parameter is the name for the context (`ctx`, or `_ctx` if
/// unused); the rest are `name: Type` with `Type: FromArg`, taken from the
/// syscall's argument registers in order. Arguments after the last one listed are ignored.
///
/// A handler whose first parameter is `this: &Type`, `Type` a plain name
/// (a subsystem of the same crate), also gets the bound method
/// `Type::name(&'static self)` with its docs.
/// For any other `this` (a tuple, a path) there's no method.
#[macro_export]
macro_rules! handler {
    (
        $(#[$meta:meta])*
        $vis:vis fn $name:ident($this:ident : &$sty:ident, $ctx:ident $(, $arg:ident : $ty:ty)* $(,)?) -> SysResult $body:block
    ) => {
        $crate::handler! { @fn $(#[$meta])* $vis fn $name($this: &$sty, $ctx $(, $arg: $ty)*) $body }

        impl $sty {
            $(#[$meta])*
            $vis fn $name(&'static self) -> impl $crate::syscall::HandlerFn {
                move |ctx, args| $name(self, ctx, args)
            }
        }
    };
    (
        $(#[$meta:meta])*
        $vis:vis fn $name:ident($this:ident : &$sty:ty, $ctx:ident $(, $arg:ident : $ty:ty)* $(,)?) -> SysResult $body:block
    ) => {
        $crate::handler! { @fn $(#[$meta])* $vis fn $name($this: &$sty, $ctx $(, $arg: $ty)*) $body }
    };
    (
        @fn $(#[$meta:meta])*
        $vis:vis fn $name:ident($this:ident : &$sty:ty, $ctx:ident $(, $arg:ident : $ty:ty)*) $body:block
    ) => {
        $(#[$meta])*
        #[allow(unused_assignments, unused_mut)]
        $vis fn $name($this: &$sty, $ctx: &mut $crate::Ctx, _raw: [u64; 6]) -> $crate::SysResult {
            let mut _index = 0usize;
            $(
                let $arg: $ty = $crate::args::FromArg::from_arg(_raw[_index]);
                _index += 1;
            )*
            $body
        }
    };
    (
        $(#[$meta:meta])*
        $vis:vis fn $name:ident($ctx:ident $(, $arg:ident : $ty:ty)* $(,)?) -> SysResult $body:block
    ) => {
        $(#[$meta])*
        #[allow(unused_assignments, unused_mut)]
        $vis fn $name($ctx: &mut $crate::Ctx, _raw: [u64; 6]) -> $crate::SysResult {
            let mut _index = 0usize;
            $(
                let $arg: $ty = $crate::args::FromArg::from_arg(_raw[_index]);
                _index += 1;
            )*
            $body
        }
    };
}
