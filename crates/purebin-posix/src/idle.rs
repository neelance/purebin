//! Values freed once the kernel is idle ([`drop_when_idle`]): for things
//! the scheduler or a handler may still hold a reference to in the step
//! that replaced them (a variable's view of a tree, a map's job no
//! evaluation asks for any more). Nothing keeps such a reference across
//! an idle point: a scheduler pass walks the graph anew, a handler
//! returns before the kernel is idle.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::RefCell;

/// Values to free at the next idle point.
struct Retired(RefCell<Vec<Box<dyn Any>>>);

// SAFETY: one CPU, and the kernel never runs concurrently with itself.
unsafe impl Sync for Retired {}

static RETIRED: Retired = Retired(RefCell::new(Vec::new()));

/// Frees `value` when the kernel is next idle (`kernel::at_idle`).
pub fn drop_when_idle(value: Box<dyn Any>) {
    RETIRED.0.borrow_mut().push(value);
    purebin::kernel::at_idle(|| {
        let retired = core::mem::take(&mut *RETIRED.0.borrow_mut());
        drop(retired); // outside the borrow: dropping may retire more
    });
}
