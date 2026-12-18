//! A program's trap, once its architecture decoded it ([`Trap`]): a
//! syscall, a page to map or copy, a fault, or an interrupt. The order of
//! the steps (the domain's lock, the process ended meanwhile, the timer
//! armed again) is the same on every architecture, so it's here.

use crate::trap::TrapFrame;
use crate::{cores, domain, irq, mmu, process, syscall, thread};

/// What a program's trap is, as its architecture tells.
pub(crate) enum Trap {
    Syscall,
    /// An access to a page that isn't mapped, at this address: maybe a
    /// demand-zero page's first touch.
    NotMapped(usize),
    /// A write to a read-only page, at this address: maybe a shared page's
    /// first write.
    WriteDenied(usize),
    /// Any other exception the program caused.
    Fault,
    /// An interrupt while a program ran (the kernel runs with them masked).
    Interrupt,
}

/// Handles `trap`. A fault that kills the program is reported by `fault`,
/// which returns the signal Linux would send.
#[inline(always)]
pub(crate) fn handle(trap: Trap, frame: &mut TrapFrame, fault: impl FnOnce(&TrapFrame) -> u32) {
    domain::enter(thread::current_domain());
    match trap {
        Trap::Interrupt => irq::handle(frame),
        // Its process ended meanwhile, by another core: on to another
        // thread.
        _ if thread::current_gone() => thread::schedule_if_needed(frame),
        Trap::Syscall => syscall::dispatch(frame),
        // First touch of a demand-zero page (anonymous mmap): map it and
        // retry.
        Trap::NotMapped(addr) if mmu::fault_in(addr) => {}
        // First write to a shared page (embedded code or data): copy it
        // and retry.
        Trap::WriteDenied(addr) if mmu::copy_on_write(addr) => {}
        // A fault: its process is killed by the signal Linux would send
        // (its handlers aren't run). That ends the process only: the
        // kernel's exit code comes from its jobs, which may be that
        // process's status, a graph's run that failed, or neither.
        _ => {
            let signal = fault(frame);
            // Ending a process needs the kernel lock; while this waited
            // for it, another core may have ended the process already.
            if domain::upgrade() || !thread::current_gone() {
                process::current_process().kill(signal);
            }
            thread::schedule_if_needed(frame);
        }
    }
    // The timer is armed for the slice's end or this core's earliest
    // deadline. Only a switch starts a slice or adds a deadline (a thread
    // blocks on its own core, which then switches), and it arms the timer
    // itself. Anything else that touched the timer (its interrupt, a wait
    // for a lock, `irq::drain`) leaves it unkept: armed again here. A
    // timer that goes off early (a deadline gone, a slice renewed) is armed
    // again then.
    if !cores::timer_kept() {
        thread::arm_timer();
    }
    domain::leave();
}
