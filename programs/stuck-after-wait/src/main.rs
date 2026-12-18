//! Kernel whose one goal is a node that never becomes ready and has
//! nothing in flight anywhere. Nothing can move it, so the kernel must
//! report the deadlock (103), not stay up for it. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;

use purebin_graph::{Node, Step};
use purebin_machine::{Failure, Kernel};
use purebin_run::until;

purebin_machine::entry!(setup);

/// A node that never becomes ready, as a download would be whose answer
/// nothing is fetching. Nodes are told apart by address: hence the field.
struct Never(#[allow(dead_code)] u8);

impl Node for Never {
    fn ready(&self) -> bool {
        false
    }
    fn advance(&self) -> Step {
        Step::Waits
    }
}

fn setup(_k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let never = until(Box::new([Box::leak(Box::new(Never(0))) as &'static dyn Node]));
    async move {
        never.await;
        Ok(())
    }
}
