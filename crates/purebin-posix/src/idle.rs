//! Values freed once the kernel is idle ([`drop_when_idle`]), such as a
//! variable's view of a tree: the scheduler or a handler may still hold a
//! reference to one in the step that replaced it. Nothing keeps such a
//! reference across an idle point: a scheduler pass walks the graph anew,
//! and a handler returns before the kernel is idle.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::RefCell;
use core::mem;

use purebin_machine::goals;

struct Retired(RefCell<Vec<Box<dyn Any>>>);

// SAFETY: used only with the kernel lock held, which no other core has then.
unsafe impl Sync for Retired {}

static RETIRED: Retired = Retired(RefCell::new(Vec::new()));

/// Frees `value` when the kernel is next idle (`goals::at_idle`).
pub fn drop_when_idle(value: Box<dyn Any>) {
    RETIRED.0.borrow_mut().push(value);
    goals::at_idle(|| {
        let retired = mem::take(&mut *RETIRED.0.borrow_mut());
        drop(retired); // outside the borrow: dropping may retire more
    });
}
