//! Syscall dispatch, the handler API, stop reports and tracing.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::Cell;
use core::fmt::{self, Write};
use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::Ordering::Relaxed;
use core::task::{Context, Poll};
use core::{any, mem, ptr, slice};

use crate::args::Plain;
use crate::process::Addr;
use crate::program::ERRNOS;
use crate::thread::OnWake;
use crate::line::Line;
use crate::trap::{At, TrapFrame};
use crate::{
    Process, Program, cores, domain, klog, mmu, nr, process, ready, subsystem, thread,
};

/// Build with the `trace` feature (`cargo xtask trace`) to log every syscall.
pub const TRACE: bool = cfg!(feature = "trace");

/// A Linux error number. Handlers return `Err(Errno::...)`, and the program
/// sees `-errno`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Errno(pub u32);

/// The Linux error numbers the kernel knows: `Errno::NAME` and
/// [`errno_name`], from one list.
macro_rules! errnos {
    ($($name:ident = $n:literal),* $(,)?) => {
        #[allow(missing_docs)]
        impl Errno {
            $(pub const $name: Errno = Errno($n);)*
        }

        /// `e`'s name (`"ENOENT"`), or `"?"`.
        #[doc(hidden)]
        pub fn errno_name(e: Errno) -> &'static str {
            match e.0 {
                $($n => stringify!($name),)*
                _ => "?",
            }
        }
    };
}

errnos! {
    EPERM = 1, ENOENT = 2, ESRCH = 3, EINTR = 4, EIO = 5, ENXIO = 6, E2BIG = 7, ENOEXEC = 8,
    EBADF = 9, ECHILD = 10, EAGAIN = 11, ENOMEM = 12, EACCES = 13, EFAULT = 14, EBUSY = 16,
    EEXIST = 17, EXDEV = 18, ENODEV = 19, ENOTDIR = 20, EISDIR = 21, EINVAL = 22, ENFILE = 23,
    EMFILE = 24, ENOTTY = 25, ETXTBSY = 26, EFBIG = 27, ENOSPC = 28, ESPIPE = 29, EROFS = 30,
    EMLINK = 31, EPIPE = 32, ERANGE = 34, ENAMETOOLONG = 36, ENOSYS = 38, ENOTEMPTY = 39,
    ELOOP = 40, ENODATA = 61, EPROTO = 71, EOVERFLOW = 75, ENOTSOCK = 88, EMSGSIZE = 90,
    ENOPROTOOPT = 92, EPROTONOSUPPORT = 93, EOPNOTSUPP = 95, EAFNOSUPPORT = 97, EADDRINUSE = 98,
    EADDRNOTAVAIL = 99, ENETDOWN = 100, ENETUNREACH = 101, ECONNABORTED = 103, ECONNRESET = 104,
    ENOBUFS = 105, EISCONN = 106, ENOTCONN = 107, ESHUTDOWN = 108, ETIMEDOUT = 110,
    ECONNREFUSED = 111, EHOSTUNREACH = 113, EALREADY = 114, EINPROGRESS = 115, ECANCELED = 125,
}

impl Errno {
    /// Not an error the program sees, and nothing reads it: what comes
    /// instead is recorded elsewhere, so a caller that maps errors
    /// (`map_err(|_| EBADF)`) can't change it. The handler needs the
    /// kernel lock ([`Ctx::kernel_lock`]: a request on the core), or the
    /// syscall runs again ([`Ctx::run_again_after`]: the thread's wake).
    const NOT_SEEN: Errno = Errno(u32::MAX);
}

/// What a handler returns: `Ok(value)` goes to x0 as is, `Err(e)` as `-e`.
pub type SysResult = Result<u64, Errno>;

/// A syscall handler: gets the context and the six argument registers x0..x5.
pub type Handler = fn(&mut Ctx<'_>, [u64; 6]) -> SysResult;

/// What [`Process::syscall`](crate::Process::syscall) accepts: a `fn` or a
/// closure that is `Copy` and captures at most 16 bytes, e.g. a `&'static`
/// subsystem instance. Subsystems' methods like `fds.read()` return one.
/// It's a trait alias, implemented for every such closure. A wrapper type
/// (a `Bound` with `impl IntoHandler`) would break closure type inference
/// in every kernel.
pub trait HandlerFn: Fn(&mut Ctx<'_>, [u64; 6]) -> SysResult + Copy + 'static {}
impl<F: Fn(&mut Ctx<'_>, [u64; 6]) -> SysResult + Copy + 'static> HandlerFn for F {}

/// A future a thread waits for ([`Ctx::wait`]), parked in its process's
/// state until its waker fires.
pub(crate) struct Parked {
    tid: u64,
    host: bool,
    /// From [`Ctx::run_again_after`]: it holds no progress.
    run_again: bool,
    future: SysFuture,
}

type SysFuture = Pin<Box<dyn Future<Output = SysResult>>>;

/// What a handler can see and touch.
pub struct Ctx<'a> {
    /// The program's registers at the syscall. x0 is overwritten with the result.
    pub frame: &'a mut TrapFrame,
    /// The syscall number being handled (the one the handler was
    /// registered for: [`Native`]).
    pub nr: usize,
    /// Its arguments, as the handler got them.
    pub args: [u64; 6],
}

/// A syscall as the handlers see it: an architecture's call that another
/// call serves (x86_64's `open`, served by `openat`) is translated into
/// that one before dispatch (`arch::translate`). Where the call's result
/// differs from the one serving it (`dup2(fd, fd)` returns `fd`, `time`
/// the seconds of `clock_gettime`), `finish` makes it from that one's
/// success, for a handler that answers at once. What another
/// architecture does without a syscall (x86_64's `arch_prctl` setting
/// the thread pointer, an instruction on AArch64) the architecture
/// answers itself: no harness registers it.
pub(crate) struct Native {
    pub(crate) nr: usize,
    pub(crate) args: [u64; 6],
    pub(crate) finish: Option<fn(&TrapFrame, u64) -> Result<u64, Errno>>,
}

impl Ctx<'_> {
    /// The process making the syscall.
    pub fn caller(&self) -> &'static Process {
        process::current_process()
    }

    /// For a call the handler deliberately doesn't serve (a kernel
    /// limitation, not a program mistake): logs an `UNSUPPORTED` line with
    /// the call site and aborts the caller's run, not to be retried
    /// ([`Process::abort`](crate::Process::abort)). An error code would let the program go on and
    /// report something unrelated (git: "cannot fork()"), and its result
    /// would depend on the kernel rather than on its inputs. The calling
    /// thread doesn't continue: the handler returns the error this gives,
    /// which nobody sees. In a local handler (`local_list.rs`) that error
    /// may instead be the one asking for the kernel lock (an abort needs
    /// it), so call this before changing anything, as
    /// [`kernel_lock`](Self::kernel_lock) says.
    ///
    /// An answer a program can live with (an option it only tries) is a
    /// plain error instead, named in the handler's description.
    ///
    /// `return Err(ctx.unsupported(format_args!("command {cmd}")))`
    pub fn unsupported(&self, what: fmt::Arguments<'_>) -> Errno {
        if let Err(e) = kernel_lock() {
            return e;
        }
        klog!(
            "{}UNSUPPORTED: {} at {}",
            process::Label,
            describe(self.nr, &self.args).as_str(),
            self.frame.at_syscall()
        );
        klog!("  {what}. Write a custom handler if the program needs this.");
        let caller = process::current_process();
        if let Some(n) = caller.program().counts.unsupported.get(self.nr) {
            n.fetch_add(1, Relaxed);
        }
        caller.abort("a call the kernel doesn't serve (UNSUPPORTED)", false);
        Errno::ENOSYS
    }

    // The program's memory is only ever copied, never a Rust reference:
    // its other threads may write it on other cores meanwhile, so a
    // handler sees one copy of what it read, and a concurrent write gives
    // other bytes (as on Linux), not a reference that changes under it.

    /// Copies the program's memory at `ptr` into `out`, or `EFAULT` if any
    /// of it is unmapped.
    pub fn read_user_bytes(&self, ptr: u64, out: &mut [u8]) -> Result<(), Errno> {
        if out.is_empty() {
            return Ok(());
        }
        if !mmu::user_range(ptr as usize, out.len(), false) {
            return Err(Errno::EFAULT);
        }
        // SAFETY: the range is mapped in the current space (made so just
        // above); copied, not referenced, and `out` is the kernel's.
        unsafe { ptr::copy_nonoverlapping(ptr as *const u8, out.as_mut_ptr(), out.len()) };
        Ok(())
    }

    /// `len` bytes of the program's memory at `ptr`, copied.
    pub fn user_vec(&self, ptr: u64, len: usize) -> Result<Vec<u8>, Errno> {
        let mut v = vec![0; len];
        self.read_user_bytes(ptr, &mut v)?;
        Ok(v)
    }

    /// Copies `data` into the program's memory at `ptr`, or `EFAULT` if any
    /// of it is unmapped. Shared pages there get their private copy first
    /// (copy-on-write); only the pages written are mapped.
    pub fn write_user_bytes(&mut self, ptr: u64, data: &[u8]) -> Result<(), Errno> {
        if data.is_empty() {
            return Ok(());
        }
        if !mmu::user_range(ptr as usize, data.len(), true) {
            return Err(Errno::EFAULT);
        }
        // SAFETY: the range is mapped and writable in the current space
        // (made so just above); `data` is the kernel's.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len()) };
        Ok(())
    }

    /// Sets `len` bytes of the program's memory at `ptr` to `byte`.
    pub fn fill_user(&mut self, ptr: u64, len: usize, byte: u8) -> Result<(), Errno> {
        if len == 0 {
            return Ok(());
        }
        if !mmu::user_range(ptr as usize, len, true) {
            return Err(Errno::EFAULT);
        }
        // SAFETY: as `write_user_bytes`.
        unsafe { ptr::write_bytes(ptr as *mut u8, byte, len) };
        Ok(())
    }

    /// Copies `len` bytes of the program's memory from `from` to `to`
    /// (`mremap`): `EFAULT` if either range isn't mapped.
    pub fn copy_user(&mut self, from: u64, to: u64, len: usize) -> Result<(), Errno> {
        if len == 0 {
            return Ok(());
        }
        if !mmu::user_range(from as usize, len, false) || !mmu::user_range(to as usize, len, true) {
            return Err(Errno::EFAULT);
        }
        // SAFETY: both ranges mapped (the target writable), made so just
        // above; `ptr::copy` allows overlap.
        unsafe { ptr::copy(from as *const u8, to as *mut u8, len) };
        Ok(())
    }

    /// A NUL-terminated string from the program, without the NUL, copied.
    /// Longer than `max` bytes is `ENAMETOOLONG`, the errno Linux uses for
    /// paths. It's read a page at a time, up to the NUL.
    pub fn user_cstr(&self, ptr: u64, max: usize) -> Result<Vec<u8>, Errno> {
        let mut s = Vec::new();
        loop {
            let at = ptr.wrapping_add(s.len() as u64);
            let in_page = mmu::PAGE_SIZE - (at as usize % mmu::PAGE_SIZE);
            let mut chunk = [0u8; 256];
            let n = in_page.min(chunk.len());
            self.read_user_bytes(at, &mut chunk[..n])?;
            if let Some(end) = chunk[..n].iter().position(|&b| b == 0) {
                s.extend_from_slice(&chunk[..end]);
                return if s.len() > max {
                    Err(Errno::ENAMETOOLONG)
                } else {
                    Ok(s)
                };
            }
            s.extend_from_slice(&chunk[..n]);
            if s.len() > max {
                return Err(Errno::ENAMETOOLONG);
            }
        }
    }

    /// Reads a plain value (e.g. a `#[repr(C)]` struct of integers) from
    /// program memory.
    pub fn read_user<T: Plain>(&self, ptr: u64) -> Result<T, Errno> {
        let mut v = mem::MaybeUninit::<T>::uninit();
        // SAFETY: the bytes of `v`, written whole by the copy below.
        let bytes =
            unsafe { slice::from_raw_parts_mut(v.as_mut_ptr().cast::<u8>(), size_of::<T>()) };
        self.read_user_bytes(ptr, bytes)?;
        // SAFETY: every byte written, and any bytes are a valid `T` (`Plain`).
        Ok(unsafe { v.assume_init() })
    }

    /// Writes a plain value into program memory.
    pub fn write_user<T: Plain>(&mut self, ptr: u64, value: T) -> Result<(), Errno> {
        if !mmu::user_range(ptr as usize, size_of::<T>(), true) {
            return Err(Errno::EFAULT);
        }
        // SAFETY: mapped and writable (made so just above); an unaligned
        // write of the whole value.
        unsafe { (ptr as *mut T).write_unaligned(value) };
        Ok(())
    }

    /// Blocks the calling thread once this handler returns, until a wake
    /// of `key` ([`thread::Key`]: [`thread::wake`] of an object,
    /// [`thread::wake_futex`]) or the `deadline` (ns since boot,
    /// [`uptime_ns`](crate::clock::uptime_ns)). Other threads run
    /// meanwhile. On timeout the program sees what the handler returned;
    /// when woken, what `on_wake` says. For a wait on another program or a
    /// descriptor, which a signal ends; one for something that ends
    /// without the program is [`wait`](Self::wait).
    ///
    /// ```ignore
    /// ctx.block(Key::Futex(addr), deadline, OnWake::Return(0));
    /// Err(Errno::ETIMEDOUT) // what the program sees if the deadline passes first
    /// ```
    pub fn block(&mut self, key: impl Into<thread::Key>, deadline: Option<u64>, on_wake: OnWake) {
        let clobbered = self.frame.syscall_clobbered();
        thread::block(key.into(), deadline, on_wake, false, self.nr, clobbered);
    }

    /// Like [`block`](Self::block), for a wait only the host can end (data
    /// from a device, e.g. a connection to the host). While a thread waits
    /// like this, the kernel keeps polling devices instead of reporting a
    /// deadlock.
    pub fn block_for_host(
        &mut self,
        key: impl Into<thread::Key>,
        deadline: Option<u64>,
        on_wake: OnWake,
    ) {
        thread::block(key.into(), deadline, on_wake, true, self.nr, self.frame.syscall_clobbered());
    }

    /// Waits for `future`, for something that ends without the program (a
    /// cache read, a host file, a graph value), and returns its output as
    /// the syscall's result (`thread`'s docs: waiting). A wait for another
    /// program is a [`block`](Self::block) instead.
    ///
    /// The future is polled at once; if it is pending, it is parked and
    /// polled again whenever its waker fires, under the kernel lock (taken
    /// first, as [`kernel_lock`](Self::kernel_lock) does), on the calling
    /// thread's core. Inside a poll, [`Ctx::with`] reaches the syscall's
    /// `Ctx`. The wait is uninterruptible: a signal comes once the future
    /// finished, and a snapshot of the process waits for it (the process
    /// runs on meanwhile, so it is copied as it is then). So the future
    /// must finish without the program: one that waits for the program
    /// (for the thread a snapshot stopped) ends in a deadlock report.
    /// `host`: only the host ends the wait (a cache read), so the kernel
    /// polls the devices instead of reporting a deadlock. A future that
    /// waits for a time awaits a [`clock::Timer`](crate::clock::Timer).
    ///
    /// ```ignore
    /// return ctx.wait(async move {
    ///     let bytes = file.fetch().await?;
    ///     Ctx::with(|ctx| ctx.write_user_bytes(buf, &bytes))?;
    ///     Ok(bytes.len() as u64)
    /// }, true);
    /// ```
    pub fn wait(
        &mut self,
        future: impl Future<Output = SysResult> + 'static,
        host: bool,
    ) -> SysResult {
        kernel_lock()?;
        match self.poll(Box::pin(future), host, false) {
            Poll::Ready(result) => result,
            Poll::Pending => Ok(0), // not seen: the thread runs the syscall again when woken
        }
    }

    /// `future`'s output if it is ready at once, and the handler goes on.
    /// Else it waits for it as [`wait`](Self::wait) does, then runs the
    /// syscall again from the start: for a handler that only needs
    /// something to be there (a file's bytes) and computes its result from
    /// scratch, which is cheap and commits nothing twice. Return the
    /// error; the program doesn't see it. Such a future holds no progress,
    /// so a snapshot doesn't wait for it: it drops it, and the copy runs
    /// the syscall again.
    ///
    /// ```ignore
    /// let bytes = ctx.run_again_after(file.fetched(), true)?;
    /// ```
    pub fn run_again_after<T: 'static>(
        &mut self,
        future: impl Future<Output = T> + 'static,
        host: bool,
    ) -> Result<T, Errno> {
        kernel_lock()?;
        let out = Rc::new(Cell::new(None));
        let put = out.clone();
        let again = async move {
            put.set(Some(future.await));
            Err(Errno::NOT_SEEN)
        };
        match self.poll(Box::pin(again), host, true) {
            Poll::Ready(_) => Ok(out.take().expect("set when ready")),
            Poll::Pending => Err(Errno::NOT_SEEN),
        }
    }

    /// Polls a future the calling thread waits for ([`wait`](Self::wait)):
    /// its output, or it is parked (the thread blocks).
    fn poll(&mut self, mut future: SysFuture, host: bool, run_again: bool) -> Poll<SysResult> {
        let waker = thread::polling();
        let me = cores::mine();
        me.ctx.store(ptr::from_mut(self) as usize, Relaxed);
        let polled = future.as_mut().poll(&mut Context::from_waker(&waker));
        me.ctx.store(0, Relaxed);
        match polled {
            Poll::Ready(result) => {
                thread::future_done();
                Poll::Ready(result)
            }
            Poll::Pending => {
                let tid = thread::current_tid();
                process::current_process()
                    .state()
                    .futures
                    .push(Parked { tid, host, run_again, future });
                thread::park(host, run_again, self.nr, self.frame.syscall_clobbered());
                Poll::Pending
            }
        }
    }

    /// Calls `f` with the `Ctx` of the syscall whose future is being polled
    /// ([`wait`](Self::wait)): its program's memory and registers. Only
    /// inside such a poll, and not across an `.await`.
    pub fn with<R>(f: impl FnOnce(&mut Ctx<'_>) -> R) -> R {
        let me = cores::mine();
        let ctx = me.ctx.swap(0, Relaxed);
        assert!(ctx != 0, "Ctx::with outside a future's poll (Ctx::wait)");
        // SAFETY: set by `poll` to the `Ctx` it was called on, which lives
        // until the poll returns, and taken out while `f` has it.
        let r = f(unsafe { &mut *(ctx as *mut Ctx<'_>) });
        me.ctx.store(ctx, Relaxed);
        r
    }

    /// Lets other runnable threads run before the caller continues.
    pub fn yield_now(&mut self) {
        thread::yield_now();
    }

    /// The calling thread's id. The main thread's is the pid.
    pub fn tid(&self) -> u64 {
        thread::current_tid()
    }

    /// Facts about the loaded program, exclusively while the returned guard
    /// lives. Don't keep it across other calls into the kernel.
    pub fn process(&mut self) -> process::StateRef<'static, process::ProcessInfo> {
        process::current_process().state().map(|s| &mut s.process)
    }

    /// For a local handler (`local_list.rs`: it runs under its domain's
    /// lock alone) that needs the kernel lock on one of its paths (a file
    /// mapping in `fds.mmap()`): `Ok` if it holds it. Otherwise return the
    /// error, before changing anything: the handler is called again with
    /// the kernel lock.
    ///
    /// ```ignore
    /// ctx.kernel_lock()?;
    /// ```
    pub fn kernel_lock(&self) -> Result<(), Errno> {
        kernel_lock()
    }
}

/// [`Ctx::kernel_lock`] for code a handler calls that has no `Ctx`
/// (`purebin_posix::fd::Fds::get`, for a file a local handler can't use).
/// Outside a trap the caller holds the kernel lock: `Ok`.
pub fn kernel_lock() -> Result<(), Errno> {
    if cores::held() {
        Ok(())
    } else {
        cores::mine().wants_kernel_lock.store(true, Relaxed);
        Err(Errno::NOT_SEEN)
    }
}

/// The handlers that run under their domain's lock alone, without the
/// kernel lock: what they touch is the calling process's (its state, its
/// memory, its threads' waits). Named as `type_name` names them.
const LOCAL: &[&str] = {
    /// A plain handler: its path.
    macro_rules! f {
        ($first:ident $(:: $rest:ident)*) => {
            concat!(stringify!($first) $(, "::", stringify!($rest))*)
        };
    }
    /// A bound handler: its closure, in `handlers` of the type's module.
    macro_rules! m {
        ($first:ident $(:: $rest:ident)*, $ty:ident, $method:ident) => {
            concat!(
                stringify!($first) $(, "::", stringify!($rest))*,
                "::handlers::<impl ",
                stringify!($first) $(, "::", stringify!($rest))*,
                "::", stringify!($ty), ">::", stringify!($method), "::{{closure}}"
            )
        };
    }
    include!("local_list.rs")
};

pub(crate) fn dispatch(frame: &mut TrapFrame) {
    let Some(Native {
        nr,
        args,
        finish,
    }) = crate::arch::translate(frame)
    else {
        return thread::schedule_if_needed(frame);
    };
    let pc = frame.syscall_pc();
    // The program's state is borrowed briefly, never across the handler,
    // which may use it too.
    let p = process::current_process();
    let program = p.program();
    // The syscall again of a thread woken for its future (`Ctx::wait`):
    // that future is polled instead of the handler.
    let (handler, parked) = {
        let mut s = p.state();
        let handler = s.image().syscalls.get(nr).copied().flatten();
        let tid = thread::current_tid();
        let parked = s.futures.iter().position(|f| f.tid == tid).map(|i| s.futures.swap_remove(i));
        (handler, parked)
    };
    // Handlers that aren't local need the kernel lock too, as futures do;
    // taking it may wait, and meanwhile another core may end the process.
    if (parked.is_some() || !handler.is_some_and(|h| h.local)) && !take_kernel_lock() {
        return thread::schedule_if_needed(frame);
    }
    let counts = &program.counts;
    if handler.is_some() && parked.is_none() {
        counts.calls[nr].fetch_add(1, Relaxed);
    }
    let permissive = counts.permissive.load(Relaxed);

    let call = if TRACE || handler.is_none() {
        Some(describe(nr, &args))
    } else {
        None
    };

    let run =
        |h: &Registered, frame: &mut TrapFrame| (h.call)(&h.data, &mut Ctx { frame, nr, args }, args);
    // A held exit (`Process::hold_exit`) blocks for good instead: what
    // stops the process there, after this syscall, sees it exiting.
    let held = parked.is_none().then(|| p.take_held_exit(nr)).flatten();
    let result = match (parked, handler) {
        _ if let Some((f, arg)) = held => {
            let never = thread::Object::of(&HELD_EXIT).into();
            thread::block(never, None, OnWake::Restart, false, nr, frame.syscall_clobbered());
            after_this_syscall(f, arg);
            Ok(0)
        }
        (Some(f), _) => {
            let mut ctx = Ctx { frame, nr, args };
            match ctx.poll(f.future, f.host, f.run_again) {
                Poll::Ready(_) if f.run_again => {
                    thread::run_again(nr, ctx.frame.syscall_clobbered());
                    Err(Errno::NOT_SEEN)
                }
                Poll::Ready(result) => result,
                Poll::Pending => Ok(0), // not seen: polled again when woken
            }
        }
        (None, Some(h)) => {
            let wants = &cores::mine().wants_kernel_lock;
            wants.store(false, Relaxed);
            let r = run(&h, frame);
            if wants.swap(false, Relaxed) {
                if !take_kernel_lock() {
                    return thread::schedule_if_needed(frame);
                }
                run(&h, frame)
            } else {
                r
            }
        }
        (None, None) if permissive => {
            klog!(
                "{}unimplemented syscall {}, returning -ENOSYS (pc {})",
                process::Label,
                call.as_ref().unwrap().as_str(),
                Addr(pc)
            );
            Err(Errno::ENOSYS)
        }
        (None, None) => stop(nr, call.as_ref().unwrap(), frame.at_syscall()),
    };

    let result = match finish {
        Some(finish) => result.and_then(|v| finish(frame, v)),
        None => result,
    };
    frame.set_result(match result {
        Ok(v) => v,
        Err(e) => (-(e.0 as i64)) as u64,
    });
    let done = thread::syscall_done(frame);
    if let Err(e) = result
        && handler.is_some()
        && done == thread::Done::Returns
    {
        counts.failed[nr].fetch_add(1, Relaxed);
        let e = (e.0 as usize).min(ERRNOS - 1);
        counts.failed_errnos[nr][e / 64].fetch_or(1 << (e % 64), Relaxed);
    }

    if TRACE {
        let call = call.as_ref().unwrap().as_str();
        let mut tid = Line::new();
        let _ = write!(tid, "{}", process::Label);
        let _ = write!(tid, "[{}] ", thread::current_label());
        let tid = tid.as_str();
        match result {
            _ if done == thread::Done::Blocks => klog!("{tid}{call} blocks"),
            _ if done == thread::Done::RunsAgain => klog!("{tid}{call} runs again"),
            Ok(v) => klog!("{tid}{call} = {v:#x}"),
            Err(e) => klog!("{tid}{call} = -{} ({})", e.0, errno_name(e)),
        }
    }
    // SAFETY: the calling core's entry, set by its handler.
    let me = cores::mine();
    let f = me.after_fn.swap(0, Relaxed);
    if f != 0 {
        // SAFETY: a `fn(usize)` stored by `after_this_syscall`.
        let f: fn(usize) = unsafe { mem::transmute::<usize, fn(usize)>(f) };
        f(me.after_arg.load(Relaxed));
    }
    thread::schedule_if_needed(frame);
}

/// The calling core's thread takes the kernel lock as well as its
/// domain's (`domain::upgrade`). False if its process ended meanwhile: the
/// trap goes on to another thread.
fn take_kernel_lock() -> bool {
    domain::upgrade() || !thread::current_gone()
}

/// The key a held exit blocks on, which nothing wakes: each clone runs the
/// exit again ([`Process::hold_exit`](crate::process::Process::hold_exit)).
static HELD_EXIT: u8 = 0;

/// Calls `f(arg)` once, after the running syscall's handler has returned,
/// before devices are polled or another thread runs. By then the result is
/// in the thread's registers, saved in its slot if it blocked, so every
/// thread of the process has its registers there. That's what
/// [`Process::stop`](crate::process::Process::stop) needs.
pub fn after_this_syscall(f: fn(usize), arg: usize) {
    let me = cores::mine();
    me.after_arg.store(arg, Relaxed);
    me.after_fn.store(f as usize, Relaxed);
}

/// How a registered handler is written in `p.syscall`: its path. A
/// subsystem's bound handler, whose type is the closure
/// `purebin_posix::fd::Fds::read::{{closure}}`, is shown as `fds.read()`:
/// by convention, the instance is named after its type.
pub(crate) fn display_name(name: &str) -> Line {
    let mut line = Line::new();
    let bound = name.strip_suffix("::{{closure}}");
    let mut parts = bound.unwrap_or("").rsplit("::");
    // A method of an inherent impl ends `<impl path::Type>::method`.
    match (
        parts.next(),
        parts.next().map(|ty| ty.trim_end_matches('>')),
    ) {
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

/// Whether the summary has the programs' syscalls
/// ([`Kernel::no_syscall_summary`](crate::Kernel::no_syscall_summary)).
pub(crate) static SYSCALL_SUMMARY: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(true);

/// Prints which syscalls the program made, how often, and which handler (and
/// so which shortcut) answered them, then the subsystems' lines. Called
/// once when the kernel exits.
pub(crate) fn print_summary() {
    let syscalls = SYSCALL_SUMMARY.load(Relaxed);
    if syscalls {
        for program in process::programs() {
            print_program_summary(program);
        }
    }
    if syscalls && process::processes().next().is_some() {
        use core::sync::atomic::Ordering::Relaxed;
        let used = (mmu::RAM_SIZE - mmu::free_memory()) >> 20;
        let (shared, copied, taken) = (
            mmu::SHARED_PAGES.load(Relaxed),
            mmu::COPIED_PAGES.load(Relaxed),
            mmu::TAKEN_PAGES.load(Relaxed),
        );
        klog!(
            "  memory: {used} MiB of {} MiB RAM used (kernel image included); {shared} pages shared with embedded binaries; {copied} shared pages copied on write, {taken} taken by their last holder",
            mmu::RAM_SIZE >> 20
        );
        klog!(
            "  kernel stack: peak {} KiB of {} KiB",
            crate::kstack::stack_peak() >> 10,
            crate::kstack::stack_size() >> 10
        );
    }
    for s in subsystem::all_subsystems() {
        s.summary();
    }
}

/// The summary lines for one program, all its processes' calls.
fn print_program_summary(program: &'static Program) {
    let program_name = program.name();
    // A report, maybe after a panic that left the state borrowed: skip
    // rather than panic again.
    let Some(k) = program.try_state() else {
        klog!("syscall summary of {program_name}: not available (the program's state is in use)");
        return;
    };
    let c = &program.counts;
    let calls = |nr: usize| c.calls[nr].load(Relaxed);
    let total: u32 = (0..=nr::MAX).map(calls).sum();
    if total == 0 && k.handlers.iter().all(|s| s.is_none()) {
        return; // no program ran
    }
    let kinds = (0..=nr::MAX).filter(|&nr| calls(nr) > 0).count();
    let unsupported: u32 = c.unsupported.iter().map(|n| n.load(Relaxed)).sum();
    let failed: u32 = c.failed.iter().map(|n| n.load(Relaxed)).sum();
    if process::several_processes() {
        klog!(
            "syscall summary of {}: {total} calls of {kinds} kinds, {failed} failed, {unsupported} UNSUPPORTED",
            program_name
        );
    } else {
        klog!(
            "syscall summary: {total} calls of {kinds} kinds, {failed} failed, {unsupported} UNSUPPORTED"
        );
    }
    for nr in 0..=nr::MAX {
        let (Some(handler_name), calls) = (k.handlers[nr], calls(nr)) else {
            continue;
        };
        if calls == 0 {
            continue;
        }
        let name = nr::name(nr).unwrap_or("?");
        let mut handler = Line::new();
        let shown = display_name(handler_name);
        let _ = write!(handler, "{}", shown.as_str());
        if let Some(note) = ready::note_for(nr, shown.as_str()) {
            let _ = write!(handler, " ({note})");
        }
        let failed = c.failed[nr].load(Relaxed);
        if failed > 0 {
            let _ = write!(handler, "  [{failed} failed:");
            let errnos = c.failed_errnos[nr].each_ref().map(|w| w.load(Relaxed));
            for bit in 0..ERRNOS {
                if errnos[bit / 64] & (1 << (bit % 64)) != 0 {
                    match errno_name(Errno(bit as u32)) {
                        "?" => {
                            let _ = write!(handler, " errno {bit}");
                        }
                        name => {
                            let _ = write!(handler, " {name}");
                        }
                    }
                }
            }
            let _ = write!(handler, "]");
        }
        match c.unsupported[nr].load(Relaxed) {
            0 => klog!("  {name:<18} {calls:>6}  {}", handler.as_str()),
            u => klog!(
                "  {name:<18} {calls:>6}  {}  ({u} UNSUPPORTED)",
                handler.as_str()
            ),
        }
    }
    let mut unused = Line::new();
    for (nr, handler) in k.handlers.iter().enumerate() {
        if handler.is_some() && calls(nr) == 0 {
            let _ = write!(unused, " {}", nr::name(nr).unwrap_or("?"));
        }
    }
    if !unused.as_str().is_empty() {
        klog!("  registered but never called:{}", unused.as_str());
    }
}

fn stop(nr: usize, call: &Line, at: At) -> ! {
    klog!(
        "{}STOP: unimplemented syscall {}",
        process::Label,
        call.as_str()
    );
    klog!("  at {at}");
    match nr::name(nr) {
        Some(name) => {
            let mut any = false;
            for ready in ready::find(nr) {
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
                klog!(
                    "  no ready-made handler; write one: p.syscall(nr::{}, |ctx, args| ...);",
                    Upper(name)
                );
            }
        }
        None => klog!(
            "  unknown syscall number {nr}; write a handler: p.syscall({nr}, |ctx, args| ...);"
        ),
    }
    klog!("  or call p.permissive() to return -ENOSYS for every unimplemented syscall");
    crate::exit(crate::Failure::UNIMPLEMENTED.get())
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
            0 => "F_DUPFD",
            1 => "F_GETFD",
            2 => "F_SETFD",
            3 => "F_GETFL",
            4 => "F_SETFL",
            5 => "F_GETLK",
            6 => "F_SETLK",
            7 => "F_SETLKW",
            8 => "F_SETOWN",
            9 => "F_GETOWN",
            36 => "F_OFD_GETLK",
            37 => "F_OFD_SETLK",
            38 => "F_OFD_SETLKW",
            1024 => "F_SETLEASE",
            1025 => "F_GETLEASE",
            1030 => "F_DUPFD_CLOEXEC",
            1031 => "F_SETPIPE_SZ",
            1032 => "F_GETPIPE_SZ",
            _ => return None,
        }),
        (nr::IOCTL, 1) => Some(match value {
            0x5401 => "TCGETS",
            0x5402 => "TCSETS",
            0x5403 => "TCSETSW",
            0x540f => "TIOCGPGRP",
            0x5410 => "TIOCSPGRP",
            0x5413 => "TIOCGWINSZ",
            0x5414 => "TIOCSWINSZ",
            0x541b => "FIONREAD",
            0x5421 => "FIONBIO",
            0x5450 => "FIONCLEX",
            0x5451 => "FIOCLEX",
            _ => return None,
        }),
        _ => None,
    }
}

/// If argument `i` of syscall `nr` is text (a path, a string, or the buffer
/// of a write), how many bytes of it to show. Other pointers aren't
/// previewed: arbitrary memory can look like text.
fn text_arg(nr: usize, i: usize, args: &[u64; 6]) -> Option<usize> {
    let path = match nr {
        nr::OPENAT
        | nr::OPENAT2
        | nr::NEWFSTATAT
        | nr::STATX
        | nr::FACCESSAT
        | nr::FACCESSAT2
        | nr::READLINKAT
        | nr::UNLINKAT
        | nr::MKDIRAT
        | nr::MKNODAT
        | nr::FCHMODAT
        | nr::FCHOWNAT
        | nr::UTIMENSAT
        | nr::EXECVEAT => i == 1,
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
        if (n == 0 || a.is_multiple_of(mmu::PAGE_SIZE)) && !mmu::is_user_mapped(a) {
            break;
        }
        // SAFETY: the page holding `a` is mapped (checked above when `a`
        // starts a page).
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
    let _ = write!(
        line,
        "{}\"",
        if n == MAX && limit > MAX { "..." } else { "" }
    );
}

struct Upper<'a>(&'a str);

impl fmt::Display for Upper<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0
            .chars()
            .try_for_each(|c| f.write_char(c.to_ascii_uppercase()))
    }
}

/// Bytes a registered handler may capture.
pub(crate) const HANDLER_DATA: usize = 16;

/// A registered handler. `call` turns the captured bytes back into the
/// handler and calls it; `name` is e.g. `purebin_posix::console::write` or
/// `fds.read()`.
#[derive(Clone, Copy)]
pub(crate) struct Registered {
    pub(crate) call: fn(&[usize; HANDLER_DATA / 8], &mut Ctx<'_>, [u64; 6]) -> SysResult,
    pub(crate) data: [usize; HANDLER_DATA / 8],
    pub(crate) name: &'static str,
    /// On the [`LOCAL`] list.
    pub(crate) local: bool,
}

/// Calls the handler `F` that [`registered`] stored in `data`.
pub(crate) fn trampoline<F: HandlerFn>(
    data: &[usize; HANDLER_DATA / 8],
    ctx: &mut Ctx<'_>,
    args: [u64; 6],
) -> SysResult {
    // SAFETY: `data` holds an `F` (written by `registered::<F>`); `F: Copy`,
    // so reading it out leaves nothing to drop.
    let f: F = unsafe { ptr::read(data.as_ptr() as *const F) };
    f(ctx, args)
}

/// Registers several syscalls of process `p`, one line each (`nr::`
/// implied); the same as a `p.syscall(...)` per line:
///
/// ```ignore
/// purebin_machine::syscalls!(p, {
///     READ       => fds.read(),
///     MPROTECT   => purebin_posix::ignore,        // Shortcut: all pages stay RWX
///     EXIT_GROUP => purebin_posix::process::exit,
/// });
/// ```
///
/// Helpers that register several handlers are plain functions taking `p`
/// (`sockets.register(p)`), not a table type with `replace`/`extend`.
#[macro_export]
macro_rules! syscalls {
    ($p:expr, { $($name:ident => $handler:expr),* $(,)? }) => {{
        let p: &$crate::Process = $p;
        $( p.syscall($crate::nr::$name, $handler); )*
    }};
}

/// `handler` as a table entry.
pub(crate) fn registered<F: HandlerFn>(handler: F) -> Registered {
    const {
        assert!(
            size_of::<F>() <= HANDLER_DATA && align_of::<F>() <= 8,
            "a syscall handler may capture at most 16 bytes (e.g. two &'static references)"
        )
    };
    let mut data = [0usize; HANDLER_DATA / 8];
    // SAFETY: `F` fits (checked above), and `trampoline::<F>` reads it back as `F`.
    unsafe { ptr::write(data.as_mut_ptr() as *mut F, handler) };
    let name = any::type_name::<F>();
    Registered {
        call: trampoline::<F>,
        data,
        name,
        local: LOCAL.contains(&name),
    }
}
