//! What a kernel, a process or a run ends with: `Ok(())`, or a
//! [`Failure`], a nonzero exit code. The harness's `setup` returns a
//! future of it ([`exit_code`](crate::exit_code)), and the kernel exits
//! with 0 or the failure's code ([`exit`](crate::exit())).
//!
//! The code is that of what `setup` returned, unless the kernel stops for
//! one of its own reasons:
//! - 101, [`Failure::PANIC`]: the kernel panicked or faulted.
//! - 102, [`Failure::UNIMPLEMENTED`]: a program made a syscall its table
//!   doesn't have.
//! - 103, [`Failure::DEADLOCK`]: every thread is blocked and nothing can
//!   wake one.
//! - 104, [`Failure::ABORTED`]: the exit code's process was aborted, the
//!   kernel couldn't give it an input.
//! - 105, [`Failure::BEHIND_FAILURE`]: the exit code is behind a failure
//!   (a run whose input failed), which is named first.
//!
//! A process killed by signal n has the status 128 + n, as a shell reports
//! it ([`Failure::signal`]); a program's fault kills its process with the
//! signal Linux would send (139 for `SIGSEGV`), and the kernel exits with
//! that only if the process's status is its exit code.
//!
//! ```ignore
//! async move {
//!     purebin_run::wait(build).await?;                // stop at the first failure
//!     if let Err(e) = purebin_run::wait(test).await { // or report it
//!         println!("test: {e}");                      // "test: exit 3"
//!     }
//!     Ok(())
//! }
//! ```

use core::fmt;
use core::num::NonZeroU32;

/// A failure: a nonzero exit code, a program's own or the kernel's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Failure(NonZeroU32);

impl Failure {
    /// The kernel panicked or faulted.
    pub const PANIC: Failure = Failure::code(101);
    /// A program made a syscall its table doesn't have (a STOP).
    pub const UNIMPLEMENTED: Failure = Failure::code(102);
    /// Every thread is blocked and nothing can wake any of them.
    pub const DEADLOCK: Failure = Failure::code(103);
    /// A process's code when its run was aborted
    /// ([`Process::abort`](crate::Process::abort)) and nothing starts it
    /// again: an abort not to be retried, or a tool's run after its last
    /// retry (`purebin_run::Tool::retry_backoff`).
    pub const ABORTED: Failure = Failure::code(104);
    /// What is behind a failure: a run whose input failed (a program
    /// mounting a failed run's output) never executes, and this is its
    /// code (`purebin_run::wait`). Also the kernel's when
    /// nothing can run and the exit code waits behind a failure. The
    /// failures are reported first
    /// ([`Subsystem::failed`](crate::Subsystem::failed)).
    pub const BEHIND_FAILURE: Failure = Failure::code(105);

    /// A failure with this code. Panics on 0, which isn't one (at compile
    /// time in a constant); [`status`] turns a code that may be 0 into a
    /// result.
    pub const fn code(code: u32) -> Failure {
        match NonZeroU32::new(code) {
            Some(code) => Failure(code),
            None => panic!("exit code 0 is no failure"),
        }
    }

    /// A process killed by `signal`: 128 + it, as a shell reports it.
    pub const fn signal(signal: u32) -> Failure {
        Failure::code(128 + signal)
    }

    /// Its exit code.
    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

/// An exit status as a result: 0 is `Ok(())`.
pub const fn status(code: u32) -> Result<(), Failure> {
    match NonZeroU32::new(code) {
        Some(code) => Err(Failure(code)),
        None => Ok(()),
    }
}

/// A result's exit code: 0 for `Ok(())`.
pub const fn code(result: Result<(), Failure>) -> u32 {
    match result {
        Ok(()) => 0,
        Err(f) => f.get(),
    }
}

impl From<Failure> for u32 {
    fn from(f: Failure) -> u32 {
        f.get()
    }
}

/// "exit 3"; the kernel's codes and a signal's are named: "exit 105
/// (behind a failure)", "exit 139 (signal 11)".
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let code = self.get();
        write!(f, "exit {code}")?;
        match *self {
            Failure::PANIC => f.write_str(" (kernel panic)"),
            Failure::UNIMPLEMENTED => f.write_str(" (unimplemented syscall)"),
            Failure::DEADLOCK => f.write_str(" (deadlock)"),
            Failure::ABORTED => f.write_str(" (aborted)"),
            Failure::BEHIND_FAILURE => f.write_str(" (behind a failure)"),
            _ if code > 128 && code < 128 + 65 => write!(f, " (signal {})", code - 128),
            _ => Ok(()),
        }
    }
}
