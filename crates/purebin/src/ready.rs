//! The ready-made syscall handlers of the subsystem crates
//! (`purebin-posix`, `purebin-net`, ...), as strings: what stop reports
//! suggest for an unimplemented syscall and the notes the syscall summary
//! prints.
//!
//! Only strings: a function pointer here would link every ready-made
//! handler (and what it uses) into every kernel, whether registered or
//! not. The list is `ready_list.rs`; `crates/purebin-all` includes it too,
//! with macros that check every path names a handler (`cargo xtask test`
//! builds it).

/// A ready-made handler: which syscall it answers, its path (what to write
/// in `p.syscall`), and its shortcut in one line.
pub struct Ready {
    pub nr: usize,
    /// What to write in `p.syscall`, e.g. `purebin_posix::console::write`
    /// or `fds.read()`.
    pub path: &'static str,
    /// For a bound handler, the line that creates its subsystem instance
    /// (e.g. `let fds = purebin_posix::fd::Fds::new(p);`); empty otherwise.
    pub needs: &'static str,
    /// What it does and which shortcut it takes; printed in stop reports and
    /// the syscall summary. Details are in the handler's doc comment.
    pub note: &'static str,
}

/// `r!(nr::WRITE, purebin_posix::console::write, "note")`: a plain handler.
macro_rules! r {
    ($nr:expr, $first:ident $(:: $rest:ident)*, $note:expr) => {
        Ready { nr: $nr, path: concat!(stringify!($first) $(, "::", stringify!($rest))*), needs: "", note: $note }
    };
}

/// `b!(nr::READ, fds.read(), purebin_posix::fd::Fds, FDS, "note")`: a
/// handler bound to a subsystem instance; `FDS` is the line that creates it.
macro_rules! b {
    ($nr:expr, $var:ident . $method:ident (), $($ty:ident)::+, $needs:ident, $note:expr) => {
        Ready { nr: $nr, path: concat!(stringify!($var), ".", stringify!($method), "()"), needs: $needs, note: $note }
    };
}

const FDS: &str = "let fds = purebin_posix::fd::Fds::new(p);";
const FILES: &str = "let files = purebin_posix::fs::Files::new(fds, root);  // root: purebin_posix::fs::Tree::empty()";
const POLL: &str = "let poll = purebin_posix::poll::Poll::new(fds);";
#[allow(dead_code)]
const PIPES: &str = "let pipes = purebin_posix::pipe::Pipes::new(fds);";
const PROCS: &str = "let procs = purebin_posix::spawn::Processes::new();  // programs from procs.program(...), see purebin_posix::spawn";
const ENTROPY: &str = "let entropy = purebin_posix::random::Entropy::open(purebin_posix::host_entropy!());";
const SOCKETS: &str = "let sockets = purebin_net::Sockets::new(net, fds);  // net: purebin_net::Net::new()";

use crate::nr;

/// Every ready-made handler, with its shortcut.
#[rustfmt::skip]
pub const ALL: &[Ready] = include!("ready_list.rs");

/// The ready-made handlers for syscall `nr` (several when a subsystem
/// offers its own, e.g. `purebin_posix::console::write` and `fds.write()`).
pub fn find(nr: usize) -> impl Iterator<Item = &'static Ready> {
    ALL.iter().filter(move |r| r.nr == nr)
}

/// The shortcut note for ready-made handler `path` registered for syscall
/// `nr` (the same handler can mean different things for different syscalls,
/// e.g. `purebin_posix::ignore`). `None` for custom handlers.
pub fn note_for(nr: usize, path: &str) -> Option<&'static str> {
    ALL.iter().find(|r| r.nr == nr && r.path == path && !r.note.is_empty()).map(|r| r.note)
}
