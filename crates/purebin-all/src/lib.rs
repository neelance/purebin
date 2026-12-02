//! Every purebin crate in one place (for `cargo doc`), and the check that
//! every entry of the ready-made handler list (`purebin_machine::ready`, which
//! only has strings) names a real handler: `ready_list.rs` included with
//! macros that make each path a `const` (no code or data). `cargo xtask
//! test` builds this crate.

#![no_std]

pub use purebin_machine as machine;
pub use purebin_dashboard as dashboard;
pub use purebin_fetch as fetch;
pub use purebin_dashboard_files as dashboard_files;
pub use purebin_git as git;
pub use purebin_host as host;
pub use purebin_map as map;
pub use purebin_net as net;
pub use purebin_node as node;
pub use purebin_posix as posix;
pub use purebin_timeline as timeline;

use purebin_machine::{Handler, nr};

/// A plain handler: the path must be a [`Handler`].
macro_rules! r {
    ($nr:expr, $($path:ident)::+, $note:expr) => {{
        const _: Handler = $($path)::+;
        let _ = $nr;
        0u8
    }};
}

/// A bound handler: the type must have the method.
macro_rules! b {
    ($nr:expr, $var:ident . $method:ident (), $($ty:ident)::+, $needs:ident, $note:expr) => {{
        const _: () = {
            let _ = $($ty)::+::$method;
        };
        let _ = $nr;
        0u8
    }};
}

#[allow(dead_code)]
const CHECKED: &[u8] = include!("../../purebin-machine/src/ready_list.rs");
