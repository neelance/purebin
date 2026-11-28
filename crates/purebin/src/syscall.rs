//! Syscall dispatch, the handler API, stop reports and tracing.

use core::fmt::{self, Write};

use crate::process::Addr;
use crate::trap::{Line, TrapFrame};
use crate::{kernel, klog, mmu, nr};

/// Build with the `trace` feature (`cargo xtask trace`) to log every syscall.
pub const TRACE: bool = cfg!(feature = "trace");

/// Exit code when the program makes a syscall nobody implemented (strict mode).
pub const EXIT_UNIMPLEMENTED: u32 = 102;

/// A Linux error number; handlers return `Err(Errno::...)` and the program sees `-errno`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Errno(pub u32);

#[allow(missing_docs)]
impl Errno {
    pub const EPERM: Errno = Errno(1);
    pub const ENOENT: Errno = Errno(2);
    pub const EINTR: Errno = Errno(4);
    pub const EIO: Errno = Errno(5);
    pub const E2BIG: Errno = Errno(7);
    pub const ENOEXEC: Errno = Errno(8);
    pub const EBADF: Errno = Errno(9);
    pub const ECHILD: Errno = Errno(10);
    pub const EAGAIN: Errno = Errno(11);
    pub const ENOMEM: Errno = Errno(12);
    pub const EACCES: Errno = Errno(13);
    pub const EFAULT: Errno = Errno(14);
    pub const EBUSY: Errno = Errno(16);
    pub const EEXIST: Errno = Errno(17);
    pub const ENODEV: Errno = Errno(19);
    pub const ENOTDIR: Errno = Errno(20);
    pub const EISDIR: Errno = Errno(21);
    pub const EINVAL: Errno = Errno(22);
    pub const EMFILE: Errno = Errno(24);
    pub const ENOTTY: Errno = Errno(25);
    pub const ENOSPC: Errno = Errno(28);
    pub const ESPIPE: Errno = Errno(29);
    pub const EROFS: Errno = Errno(30);
    pub const ERANGE: Errno = Errno(34);
    pub const ENAMETOOLONG: Errno = Errno(36);
    pub const ENOSYS: Errno = Errno(38);
    pub const ENOTEMPTY: Errno = Errno(39);
    pub const EAFNOSUPPORT: Errno = Errno(97);
    pub const ENETUNREACH: Errno = Errno(101);
    pub const ETIMEDOUT: Errno = Errno(110);
}

/// What a handler returns: `Ok(value)` goes to x0 as is, `Err(e)` as `-e`.
pub type SysResult = Result<u64, Errno>;

/// A syscall handler: gets the context and the six argument registers x0..x5.
pub type Handler = fn(&mut Ctx, [u64; 6]) -> SysResult;

/// What [`Kernel::syscall`](crate::Kernel::syscall) accepts: a `fn` or a
/// closure that is `Copy` and captures at most 16 bytes, e.g. a `&'static`
/// subsystem instance. Subsystems' methods like `fds.read()` return one.
/// (A trait alias: implemented for every such closure.) Not a wrapper
/// type: a separate `Bound` type with `impl IntoHandler` broke closure
/// type inference in every kernel.
pub trait HandlerFn: Fn(&mut Ctx, [u64; 6]) -> SysResult + Copy + 'static {}
impl<F: Fn(&mut Ctx, [u64; 6]) -> SysResult + Copy + 'static> HandlerFn for F {}

/// What a handler can see and touch.
pub struct Ctx<'a> {
    /// The program's registers at the syscall. x0 is overwritten with the result.
    pub frame: &'a mut TrapFrame,
    /// The syscall number being handled.
    pub nr: usize,
}

impl Ctx<'_> {
    /// The program making the syscall (e.g. for a handler that restarts it).
    pub fn program(&self) -> &'static crate::Program {
        crate::kernel::current_program()
    }

    /// For a case the handler deliberately doesn't support (a kernel
    /// limitation, not a program mistake): logs an `UNSUPPORTED` line with the
    /// call site and returns `err` for the handler to return. Without this, the
    /// program would only see an error code and might report something
    /// unrelated (e.g. SQLite's "disk I/O error").
    ///
    /// `ctx.unsupported(Errno::EINVAL, format_args!("command {cmd}"))`
    pub fn unsupported(&self, err: Errno, what: fmt::Arguments) -> Errno {
        let args = [self.frame.x[0], self.frame.x[1], self.frame.x[2], self.frame.x[3], self.frame.x[4], self.frame.x[5]];
        klog!("{}UNSUPPORTED: {} at pc {}, lr(x30) {}", kernel::Label, describe(self.nr, &args).as_str(), Addr(self.frame.pc - 4), Addr(self.frame.x[30]));
        klog!("  {what}; returning -{} ({}). Write a custom handler if the program needs this.", err.0, errno_name(err));
        if let Some(n) = kernel::current_program().template().state().unsupported.get_mut(self.nr) {
            *n += 1;
        }
        err
    }

    /// The program's memory at `ptr..ptr+len`, or `EFAULT` if any of it is unmapped.
    ///
    /// The slice is valid until the program runs again; don't keep it longer.
    pub fn user_bytes(&self, ptr: u64, len: u64) -> Result<&'static [u8], Errno> {
        if len == 0 {
            return Ok(&[]);
        }
        mmu::fault_in_range(ptr as usize, len as usize);
        if !mmu::is_user_range_mapped(ptr as usize, len as usize) {
            return Err(Errno::EFAULT);
        }
        Ok(unsafe { core::slice::from_raw_parts(ptr as *const u8, len as usize) })
    }

    /// Mutable version of [`user_bytes`](Self::user_bytes). Shared pages
    /// in the range get their private copy first (copy-on-write).
    pub fn user_bytes_mut(&mut self, ptr: u64, len: u64) -> Result<&'static mut [u8], Errno> {
        if len == 0 {
            return Ok(&mut []);
        }
        mmu::fault_in_range(ptr as usize, len as usize);
        mmu::make_writable(ptr as usize, len as usize);
        if !mmu::is_user_range_mapped(ptr as usize, len as usize) {
            return Err(Errno::EFAULT);
        }
        Ok(unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len as usize) })
    }

    /// A NUL-terminated string from the program (without the NUL), at most
    /// `max` bytes; longer is `ENAMETOOLONG` (the errno Linux uses for paths).
    pub fn user_cstr(&self, ptr: u64, max: usize) -> Result<&'static [u8], Errno> {
        let mut len = 0;
        loop {
            if len >= max {
                return Err(Errno::ENAMETOOLONG);
            }
            let byte = self.user_bytes(ptr + len as u64, 1)?[0];
            if byte == 0 {
                return self.user_bytes(ptr, len as u64);
            }
            len += 1;
        }
    }

    /// Reads a plain value (e.g. a `#[repr(C)]` struct) from program memory.
    pub fn read_user<T: Copy>(&self, ptr: u64) -> Result<T, Errno> {
        let b = self.user_bytes(ptr, core::mem::size_of::<T>() as u64)?;
        Ok(unsafe { (b.as_ptr() as *const T).read_unaligned() })
    }

    /// Writes a plain value into program memory.
    pub fn write_user<T: Copy>(&mut self, ptr: u64, value: T) -> Result<(), Errno> {
        let b = self.user_bytes_mut(ptr, core::mem::size_of::<T>() as u64)?;
        unsafe { (b.as_mut_ptr() as *mut T).write_unaligned(value) };
        Ok(())
    }

    /// Blocks the calling thread once this handler returns, until
    /// [`thread::wake`](crate::thread::wake)`(key, n)` or the `deadline`
    /// (nanoseconds since boot, see [`uptime_ns`](crate::clock::uptime_ns)).
    /// Other threads run meanwhile. On timeout the program sees what the
    /// handler returned; when woken, see [`OnWake`](crate::thread::OnWake).
    ///
    /// ```ignore
    /// ctx.block(addr, deadline, OnWake::Return(0));
    /// Err(Errno::ETIMEDOUT) // what the program sees if the deadline passes first
    /// ```
    pub fn block(&mut self, key: u64, deadline: Option<u64>, on_wake: crate::thread::OnWake) {
        crate::thread::block(key, deadline, on_wake, false, self.nr, self.frame.x[0]);
    }

    /// Like [`block`](Self::block), for a wait only the host can end (data
    /// from a device, e.g. a connection to the host): while a thread waits
    /// like this, the kernel keeps polling devices instead of reporting a
    /// deadlock.
    pub fn block_for_host(&mut self, key: u64, deadline: Option<u64>, on_wake: crate::thread::OnWake) {
        crate::thread::block(key, deadline, on_wake, true, self.nr, self.frame.x[0]);
    }

    /// Lets other runnable threads run before the caller continues.
    pub fn yield_now(&mut self) {
        crate::thread::yield_now();
    }

    /// The calling thread's id (1 for the main thread, which is also the pid).
    pub fn tid(&self) -> u64 {
        crate::thread::current_tid()
    }

    /// Facts about the loaded program, exclusively while the returned
    /// guard lives (don't keep it across other calls into the kernel).
    pub fn process(&mut self) -> crate::kernel::StateRef<'static, crate::process::ProcessInfo> {
        kernel::current_program().state().map(|s| &mut s.process)
    }

}

pub(crate) fn dispatch(frame: &mut TrapFrame) {
    let nr = frame.x[8] as usize;
    let args = [frame.x[0], frame.x[1], frame.x[2], frame.x[3], frame.x[4], frame.x[5]];
    let pc = frame.pc - 4; // ELR points after the SVC
    // The template's state is borrowed briefly, never across the handler
    // (which may use it too).
    let program = kernel::current_program();
    let template = program.template();
    let handler = program.state().image().syscalls.get(nr).copied().flatten();
    let permissive = {
        let mut k = template.state();
        if handler.is_some() {
            k.calls[nr] += 1;
        }
        k.permissive
    };

    let call = if TRACE || handler.is_none() { Some(describe(nr, &args)) } else { None };

    let result = match handler {
        Some(h) => (h.call)(&h.data, &mut Ctx { frame: &mut *frame, nr }, args),
        None if permissive => {
            klog!("{}unimplemented syscall {}, returning -ENOSYS (pc {})", kernel::Label, call.as_ref().unwrap().as_str(), Addr(pc));
            Err(Errno::ENOSYS)
        }
        None => stop(nr, call.as_ref().unwrap(), pc, frame.x[30]),
    };

    if let Err(e) = result
        && handler.is_some()
        && !crate::thread::current_blocked()
    {
        let mut k = template.state();
        k.failed[nr] += 1;
        k.failed_errnos[nr] |= 1 << e.0.min(63);
    }

    if TRACE {
        let call = call.as_ref().unwrap().as_str();
        let mut tid = Line::new();
        let _ = write!(tid, "{}", kernel::Label);
        if crate::thread::is_multithreaded() {
            let _ = write!(tid, "[t{}] ", crate::thread::current_tid());
        }
        let tid = tid.as_str();
        match result {
            _ if crate::thread::current_blocked() => klog!("{tid}{call} blocks"),
            Ok(v) => klog!("{tid}{call} = {v:#x}"),
            Err(e) => klog!("{tid}{call} = -{} ({})", e.0, errno_name(e)),
        }
    }
    frame.x[0] = match result {
        Ok(v) => v,
        Err(e) => (-(e.0 as i64)) as u64,
    };
    crate::thread::syscall_done();
    crate::thread::save_blocked(frame);
    kernel::poll_devices_if_due();
    crate::thread::schedule_if_needed(frame);
}

/// How a registered handler is written in `p.syscall`: its path, except
/// that a subsystem's bound handler, whose type is the closure
/// `purebin_posix::fd::Fds::read::{{closure}}`, is shown as `fds.read()` (by
/// convention, the instance is named after its type).
pub(crate) fn display_name(name: &str) -> Line {
    let mut line = Line::new();
    let bound = name.strip_suffix("::{{closure}}");
    let mut parts = bound.unwrap_or("").rsplit("::");
    // A method of an inherent impl ends `<impl path::Type>::method`.
    match (parts.next(), parts.next().map(|ty| ty.trim_end_matches('>'))) {
        (Some(method), Some(ty)) if ty.starts_with(|c: char| c.is_ascii_uppercase()) => {
            for c in ty.chars() {
                let _ = line.write_char(c.to_ascii_lowercase());
            }
            let _ = write!(line, ".{method}()");
        }
        _ => {
            let _ = line.write_str(name);
        }
    }
    line
}

/// Prints which syscalls the program made, how often, and which handler (and
/// so which shortcut) answered them. Called once when the kernel exits.
pub(crate) fn print_summary() {
    for template in kernel::templates() {
        print_template_summary(template);
    }
    if kernel::programs().next().is_some() {
        use core::sync::atomic::Ordering::Relaxed;
        let used = (mmu::RAM_SIZE - mmu::free_memory()) >> 20;
        let (shared, copied) = (mmu::SHARED_PAGES.load(Relaxed), mmu::COPIED_PAGES.load(Relaxed));
        klog!("  memory: {used} MiB of {} MiB RAM used (kernel image included); {shared} pages shared with embedded binaries, {copied} of them copied on write", mmu::RAM_SIZE >> 20);
        klog!("  kernel stack: peak {} KiB of {} KiB", crate::trap::stack_peak() >> 10, crate::trap::stack_size() >> 10);
    }
    for s in kernel::all_subsystems() {
        s.summary();
    }
}

/// The summary lines for one template (all its programs' calls).
fn print_template_summary(template: &'static crate::Template) {
    let program_name = template.name();
    // A report, maybe after a panic that left the state borrowed: skip
    // rather than panic again.
    let Some(k) = template.try_state() else {
        klog!("syscall summary of {program_name}: not available (the program's state is in use)");
        return;
    };
    let total: u32 = k.calls.iter().sum();
    if total == 0 && k.handlers.iter().all(|s| s.is_none()) {
        return; // no program ran
    }
    let kinds = k.calls.iter().filter(|&&n| n > 0).count();
    let unsupported: u32 = k.unsupported.iter().sum();
    let failed: u32 = k.failed.iter().sum();
    if kernel::several_programs() {
        klog!("syscall summary of {}: {total} calls of {kinds} kinds, {failed} failed, {unsupported} UNSUPPORTED", program_name);
    } else {
        klog!("syscall summary: {total} calls of {kinds} kinds, {failed} failed, {unsupported} UNSUPPORTED");
    }
    for nr in 0..=nr::MAX {
        let (Some(handler_name), calls) = (k.handlers[nr], k.calls[nr]) else { continue };
        if calls == 0 {
            continue;
        }
        let name = nr::name(nr).unwrap_or("?");
        let mut handler = Line::new();
        let shown = display_name(handler_name);
        let _ = write!(handler, "{}", shown.as_str());
        if let Some(note) = crate::ready::note_for(nr, shown.as_str()) {
            let _ = write!(handler, " ({note})");
        }
        if k.failed[nr] > 0 {
            let _ = write!(handler, "  [{} failed:", k.failed[nr]);
            for bit in 0..64 {
                if k.failed_errnos[nr] & (1 << bit) != 0 {
                    match (bit, errno_name(Errno(bit))) {
                        (63, _) => { let _ = write!(handler, " other"); }
                        (_, "?") => { let _ = write!(handler, " errno {bit}"); }
                        (_, name) => { let _ = write!(handler, " {name}"); }
                    }
                }
            }
            let _ = write!(handler, "]");
        }
        match k.unsupported[nr] {
            0 => klog!("  {name:<18} {calls:>6}  {}", handler.as_str()),
            u => klog!("  {name:<18} {calls:>6}  {}  ({u} UNSUPPORTED)", handler.as_str()),
        }
    }
    let mut unused = Line::new();
    for nr in 0..=nr::MAX {
        if k.handlers[nr].is_some() && k.calls[nr] == 0 {
            let _ = write!(unused, " {}", nr::name(nr).unwrap_or("?"));
        }
    }
    if !unused.as_str().is_empty() {
        klog!("  registered but never called:{}", unused.as_str());
    }
}

fn stop(nr: usize, call: &Line, pc: u64, lr: u64) -> ! {
    klog!("{}STOP: unimplemented syscall {}", kernel::Label, call.as_str());
    klog!("  at pc {}, lr(x30) {}", Addr(pc), Addr(lr));
    match nr::name(nr) {
        Some(name) => {
            let mut any = false;
            for ready in crate::ready::find(nr) {
                let label = if any { "or" } else { "ready-made handler:" };
                klog!("  {label} p.syscall(nr::{}, {});", Upper(name), ready.path);
                if !ready.note.is_empty() {
                    klog!("    ({})", ready.note);
                }
                if !ready.needs.is_empty() {
                    klog!("    needs: {}", ready.needs);
                }
                any = true;
            }
            if !any {
                klog!("  no ready-made handler; write one: p.syscall(nr::{}, |ctx, args| ...);", Upper(name));
            }
        }
        None => klog!("  unknown syscall number {nr}; write a handler: p.syscall({nr}, |ctx, args| ...);"),
    }
    klog!("  or call p.permissive() to return -ENOSYS for every unimplemented syscall");
    crate::exit(EXIT_UNIMPLEMENTED)
}

/// Formats `name(arg, arg, ...)`, showing strings that arguments point to.
fn describe(nr: usize, args: &[u64; 6]) -> Line {
    let mut line = Line::new();
    let name = nr::name(nr).unwrap_or("?");
    let count = nr::arg_count(nr).unwrap_or(6);
    let _ = write!(line, "{name}#{nr}(");
    for (i, &a) in args.iter().take(count).enumerate() {
        if i > 0 {
            let _ = write!(line, ", ");
        }
        // Small negative numbers (e.g. AT_FDCWD) read better in decimal.
        if (a as i64) < 0 && (a as i64) > -4096 {
            let _ = write!(line, "{}", a as i64);
        } else {
            let _ = write!(line, "{a:#x}");
        }
        if let Some(limit) = text_arg(nr, i, args) {
            preview(&mut line, a, limit);
        }
        if let Some(name) = constant_name(nr, i, a) {
            let _ = write!(line, "={name}");
        }
    }
    let _ = write!(line, ")");
    line
}

/// Symbolic name for command-like arguments (fcntl commands, common ioctl
/// requests), so reports read `0x6=F_SETLK` instead of a bare number.
fn constant_name(nr: usize, i: usize, value: u64) -> Option<&'static str> {
    match (nr, i) {
        (nr::FCNTL, 1) => Some(match value {
            0 => "F_DUPFD", 1 => "F_GETFD", 2 => "F_SETFD", 3 => "F_GETFL", 4 => "F_SETFL",
            5 => "F_GETLK", 6 => "F_SETLK", 7 => "F_SETLKW", 8 => "F_SETOWN", 9 => "F_GETOWN",
            36 => "F_OFD_GETLK", 37 => "F_OFD_SETLK", 38 => "F_OFD_SETLKW",
            1024 => "F_SETLEASE", 1025 => "F_GETLEASE", 1030 => "F_DUPFD_CLOEXEC",
            1031 => "F_SETPIPE_SZ", 1032 => "F_GETPIPE_SZ",
            _ => return None,
        }),
        (nr::IOCTL, 1) => Some(match value {
            0x5401 => "TCGETS", 0x5402 => "TCSETS", 0x5403 => "TCSETSW", 0x540f => "TIOCGPGRP",
            0x5410 => "TIOCSPGRP", 0x5413 => "TIOCGWINSZ", 0x5414 => "TIOCSWINSZ",
            0x541b => "FIONREAD", 0x5421 => "FIONBIO", 0x5451 => "FIOCLEX",
            _ => return None,
        }),
        _ => None,
    }
}

/// If argument `i` of syscall `nr` is text (a path, a string, or the buffer of
/// a write), how many bytes of it to show. Other pointers aren't previewed:
/// arbitrary memory can look like text.
fn text_arg(nr: usize, i: usize, args: &[u64; 6]) -> Option<usize> {
    let path = match nr {
        nr::OPENAT | nr::OPENAT2 | nr::NEWFSTATAT | nr::STATX | nr::FACCESSAT | nr::FACCESSAT2
        | nr::READLINKAT | nr::UNLINKAT | nr::MKDIRAT | nr::MKNODAT | nr::FCHMODAT
        | nr::FCHOWNAT | nr::UTIMENSAT | nr::EXECVEAT => i == 1,
        nr::RENAMEAT | nr::RENAMEAT2 | nr::LINKAT => i == 1 || i == 3,
        nr::SYMLINKAT => i == 0 || i == 2,
        nr::CHDIR | nr::CHROOT | nr::EXECVE | nr::TRUNCATE | nr::STATFS => i == 0,
        nr::WRITE | nr::PWRITE64 if i == 1 => return Some(args[2] as usize),
        _ => false,
    };
    path.then_some(usize::MAX)
}

/// If `ptr` points at readable text in program memory, appends up to `limit`
/// bytes of it in quotes.
fn preview(line: &mut Line, ptr: u64, limit: usize) {
    const MAX: usize = 40;
    let mut buf = [0u8; MAX];
    let mut n = 0;
    while n < MAX.min(limit) {
        let a = ptr as usize + n;
        if (n == 0 || a % mmu::PAGE_SIZE == 0) && !mmu::is_user_mapped(a) {
            break;
        }
        let b = unsafe { *(a as *const u8) };
        if b == 0 || !(b.is_ascii_graphic() || b == b' ' || b == b'\n' || b == b'\t') {
            break;
        }
        buf[n] = b;
        n += 1;
    }
    // A path argument is text even when it is one byte ("/", "."); for a
    // write buffer, one printable byte could be anything.
    if n == 0 || (n < 2 && limit != usize::MAX) {
        return;
    }
    let _ = write!(line, " \"");
    for &b in &buf[..n] {
        let _ = match b {
            b'\n' => write!(line, "\\n"),
            b'\t' => write!(line, "\\t"),
            b'"' => write!(line, "\\\""),
            _ => write!(line, "{}", b as char),
        };
    }
    let _ = write!(line, "{}\"", if n == MAX && limit > MAX { "..." } else { "" });
}

#[doc(hidden)]
pub fn errno_name(e: Errno) -> &'static str {
    match e.0 {
        1 => "EPERM", 2 => "ENOENT", 4 => "EINTR", 5 => "EIO", 9 => "EBADF", 11 => "EAGAIN",
        12 => "ENOMEM", 13 => "EACCES", 14 => "EFAULT", 16 => "EBUSY", 17 => "EEXIST", 18 => "EXDEV", 19 => "ENODEV", 20 => "ENOTDIR",
        21 => "EISDIR", 22 => "EINVAL", 24 => "EMFILE", 25 => "ENOTTY", 28 => "ENOSPC", 29 => "ESPIPE", 30 => "EROFS",
        32 => "EPIPE", 34 => "ERANGE", 36 => "ENAMETOOLONG", 38 => "ENOSYS", 39 => "ENOTEMPTY", 40 => "ELOOP",
        3 => "ESRCH", 6 => "ENXIO", 7 => "E2BIG", 8 => "ENOEXEC", 10 => "ECHILD", 23 => "ENFILE", 26 => "ETXTBSY",
        27 => "EFBIG", 31 => "EMLINK", 61 => "ENODATA", 71 => "EPROTO", 75 => "EOVERFLOW",
        88 => "ENOTSOCK", 90 => "EMSGSIZE", 92 => "ENOPROTOOPT", 93 => "EPROTONOSUPPORT", 95 => "EOPNOTSUPP",
        97 => "EAFNOSUPPORT", 98 => "EADDRINUSE", 99 => "EADDRNOTAVAIL", 100 => "ENETDOWN", 101 => "ENETUNREACH",
        103 => "ECONNABORTED", 104 => "ECONNRESET", 105 => "ENOBUFS", 106 => "EISCONN", 107 => "ENOTCONN",
        108 => "ESHUTDOWN", 110 => "ETIMEDOUT", 111 => "ECONNREFUSED", 113 => "EHOSTUNREACH", 114 => "EALREADY",
        115 => "EINPROGRESS", 125 => "ECANCELED",
        _ => "?",
    }
}

struct Upper<'a>(&'a str);

impl fmt::Display for Upper<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.0.chars().try_for_each(|c| f.write_char(c.to_ascii_uppercase()))
    }
}
