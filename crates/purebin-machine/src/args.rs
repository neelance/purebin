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
//!         purebin_machine::uart::write_bytes(buf.bytes(ctx, count)?);
//!         Ok(count as u64)
//!     }
//! }
//! ```
//!
//! Arguments are taken from x0, x1, ... in order. The result is an ordinary
//! `fn(&mut Ctx, [u64; 6]) -> SysResult`, registered with `p.syscall` as usual.
//!
//! A subsystem's handler takes its instance first, `fn read(this: &Fds, ctx,
//! fd: FdNum, ...)`; the macro also gives the subsystem a method of the
//! same name, with the same docs, that binds the handler to the instance:
//! `fds.read()` is `move |ctx, args| read(fds, ctx, args)`.

use core::fmt;
use core::marker::PhantomData;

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

impl<T: Copy> UserPtr<T> {
    /// Reads the value (e.g. a `#[repr(C)]` struct).
    pub fn read(self, ctx: &Ctx<'_>) -> Result<T, Errno> {
        ctx.read_user(self.addr)
    }

    /// Writes the value.
    pub fn write(self, ctx: &mut Ctx<'_>, value: T) -> Result<(), Errno> {
        ctx.write_user(self.addr, value)
    }
}

impl UserPtr<u8> {
    /// The `len` bytes starting here.
    pub fn bytes(self, ctx: &Ctx<'_>, len: usize) -> Result<&'static [u8], Errno> {
        ctx.user_bytes(self.addr, len as u64)
    }

    /// The `len` bytes starting here, writable.
    pub fn bytes_mut(self, ctx: &mut Ctx<'_>, len: usize) -> Result<&'static mut [u8], Errno> {
        ctx.user_bytes_mut(self.addr, len as u64)
    }

    /// A NUL-terminated string (without the NUL), at most `max` bytes
    /// (longer: `ENAMETOOLONG`).
    pub fn cstr(self, ctx: &Ctx<'_>, max: usize) -> Result<&'static [u8], Errno> {
        ctx.user_cstr(self.addr, max)
    }
}

/// Defines a syscall handler with typed arguments; see the [module docs](self).
///
/// The first parameter is the name for the context (`ctx`, or `_ctx` if
/// unused); the rest are `name: Type` with `Type: FromArg`, taken from x0,
/// x1, ... in order. Arguments after the last one listed are ignored.
///
/// A handler whose first parameter is `this: &Type`, `Type` a plain name
/// (a subsystem of the same crate), also gets the bound method
/// `Type::name(&'static self)` with its docs (see the [module docs](self)).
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
