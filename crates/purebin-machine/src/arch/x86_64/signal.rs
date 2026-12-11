//! The x86_64 signal frame (`crate::signal`): not written yet. A process
//! that would run a handler stops the kernel with that message instead.

use crate::syscall::{Ctx, SysResult};
use crate::trap::TrapFrame;

/// Would write signal `sig`'s frame and enter its handler.
pub(crate) fn enter_handler(
    _frame: &mut TrapFrame,
    sig: u32,
    _blocked: u64,
    _handler: u64,
    _restorer: Option<u64>,
) -> bool {
    panic!("x86_64: signal {sig}'s handler can't run: the signal frame isn't written")
}

/// `rt_sigreturn()`: no frame was ever written.
pub fn rt_sigreturn(_ctx: &mut Ctx<'_>) -> SysResult {
    panic!("x86_64: rt_sigreturn, but signal frames aren't written")
}
