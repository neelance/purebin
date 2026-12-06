//! Every purebin crate as a dependency (so `cargo doc` here documents
//! them all; nothing is re-exported), and the check that
//! every entry of the ready-made handler list (`purebin_machine::ready`, which
//! only has strings) names a real handler: `ready_list.rs` included with
//! macros that make each path a `const` (no code or data). `cargo xtask
//! test` builds this crate.

#![no_std]

// Dependencies only for the docs (the check names the others' paths):
// named here so cargo doesn't report them unused.
extern crate purebin_dashboard as _;
extern crate purebin_dashboard_files as _;
extern crate purebin_git as _;
extern crate purebin_host as _;
extern crate purebin_map as _;
extern crate purebin_node as _;
extern crate purebin_run as _;
extern crate purebin_timeline as _;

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
