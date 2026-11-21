//! Process lifetime.

use crate::nr;
use crate::syscall::{Ctx, SysResult, Syscall};

/// `exit(status)`. Shortcut: single-threaded, so this ends the whole program.
pub const EXIT: Syscall = Syscall { nr: nr::EXIT, handler: exit };

/// `exit_group(status)`
pub const EXIT_GROUP: Syscall = Syscall { nr: nr::EXIT_GROUP, handler: exit };

fn exit(_ctx: &mut Ctx, [status, ..]: [u64; 6]) -> SysResult {
    let code = (status & 0xff) as u32;
    crate::klog!("program exited with code {code}");
    crate::exit(code)
}
