//! What a core does once its architecture set it up (`arch`'s `boot`,
//! which runs its early setup and then calls these): the boot core runs
//! the harness's `setup` and starts the goals, the others set up their
//! traps and interrupts; then each runs threads.

use crate::{Kernel, cores, domain, exit_code, goals, irq, kernel, mmu, thread, trap};

unsafe extern "Rust" {
    /// Defined by the program crate with `purebin_machine::entry!`.
    fn __purebin_setup(k: &'static mut Kernel);
}

/// The boot core, its traps, stacks, page tables and interrupts set up:
/// runs `setup`, then the first thread.
pub(crate) fn main() -> ! {
    // From here on (atomics need the MMU), the kernel runs under its lock.
    cores::lock();
    crate::random::init();
    crate::clock::init();
    // SAFETY: `__purebin_setup` is the harness's `setup`, defined by
    // `entry!` with this signature; it runs once, here.
    unsafe { __purebin_setup(kernel::handle()) };
    let k = kernel::get();
    kernel::freeze();
    // Without programs of its own, a kernel may still run processes its
    // subsystems make (Program::spawn, e.g. purebin_map).
    if k.processes.get(0).is_none()
        && k.subsystems.get(0).is_none()
        && let Some(result) = exit_code::code()
    {
        crate::exit(crate::exit::code(result));
    }
    // The harness's goals begin: its processes start, and its waits make
    // their nodes goals, which the evaluator steps toward in the idle loop.
    goals::begin();
    crate::arch::boot::start_cores();
    cores::unlock();
    run()
}

/// A core other than the boot core, on the kernel's table: it sets up its
/// traps and interrupts, then runs threads like the boot core.
#[unsafe(no_mangle)]
extern "C" fn __purebin_secondary_main(_core: usize) -> ! {
    trap::init_core();
    mmu::init_core();
    irq::init_core();
    run()
}

fn run() -> ! {
    let frame = thread::first_runnable();
    domain::leave();
    trap::enter_user(frame)
}
