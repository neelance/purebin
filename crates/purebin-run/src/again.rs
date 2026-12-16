//! A run whose output's contents can't be had executes again while its
//! result stands ([`Run::make_again`]): the engine lost a file (a blob
//! evicted from the action cache), and something waits for it, in the
//! future that brings it. The run stays ready with the output it has, so
//! nothing else sees that it executes. The execution's output answers
//! whoever waits; they look in it for the contents they want, by hash. If
//! it made another result than the one that stood, that is the run's
//! result from then on, as for any execution.
//!
//! It's a goal of the graph while it's wanted, whatever else is: who waits
//! for it may be a program, which no node stands for. Executions waiting
//! for it may hold every place its tool has, or a tool's it needs, so the
//! runs it needs may take their places ([`Run::has_place`]).

use alloc::boxed::Box;
use core::ptr;

use futures_channel::oneshot;
use futures_util::future::{FutureExt, TryFutureExt};

use purebin_graph::{Node, Step, inputs_failed};
use purebin_machine::hash::hex;
use purebin_posix::fs::{Fetch, Lost, ReadSet, Tree};

use super::execution::State as ExecutionState;
use super::tool::Worker;
use super::{Answer, Run, State, engine, graph};

/// Its output is being made again.
pub(super) struct Again {
    /// The output's hash.
    of: [u8; 32],
    /// What executes it, once it does.
    worker: Option<&'static Worker>,
    /// Takes the new output; dropped, there is none.
    made: oneshot::Sender<Tree>,
    coming: Fetch<Tree>,
}

impl Run {
    /// The output of another execution, if its result's output is the tree
    /// with hash `of`. [`Lost`] if it makes none: it was aborted, or is
    /// behind a failure. None if its result is another one by now, so
    /// that tree is nothing it would make.
    #[doc(hidden)]
    pub fn make_again(&'static self, of: &[u8; 32]) -> Option<Fetch<Tree>> {
        let now = self.making_again.borrow().as_ref().map(|a| (a.of, a.coming.clone()));
        if let Some((_, coming)) = now.as_ref().filter(|(making, _)| making == of) {
            return Some(coming.clone());
        }
        if !self.stands(of) {
            return None;
        }
        // It's making an output it had before: this one after that.
        if let Some((_, before)) = now {
            let of = *of;
            let after = async move {
                let _ = before.await;
                self.make_again(&of).ok_or(Lost)?.await
            };
            return Some(after.boxed_local().shared());
        }
        purebin_machine::klog!(
            "{}: a file of `{}`'s output {} can't be had: executing it again",
            self.name(),
            self.label(),
            hex(of)
        );
        let (made, coming) = oneshot::channel();
        let coming = coming.map_err(|_| Lost).boxed_local().shared();
        *self.making_again.borrow_mut() = Some(Again {
            of: *of,
            worker: None,
            made,
            coming: coming.clone(),
        });
        self.binary_found.set(false);
        graph::want_made_again(self);
        self.state_changed();
        Some(coming)
    }

    /// True while its output is made again by an execution. Another of it
    /// waits for that.
    pub(super) fn executes_again(&self) -> bool {
        matches!(&*self.making_again.borrow(), Some(a) if a.worker.is_some())
    }

    /// True if its result's output is the tree with hash `of`.
    fn stands(&self, of: &[u8; 32]) -> bool {
        matches!(&*self.state.borrow(), State::Ended(_, out) if out.hash() == *of)
    }

    pub(super) fn making_again_node(&'static self) -> &'static AgainNode {
        self.making_again_node
            .get_or_init(|| Box::leak(Box::new(AgainNode(self))))
    }

    /// `worker`'s execution ended with `result` (exit status, output),
    /// having read `reads`. False if it wasn't to make its output again.
    pub(super) fn made_again(
        &'static self,
        worker: &Worker,
        (status, output): (u32, &Tree),
        reads: &[Option<ReadSet>],
    ) -> bool {
        let mine = |a: &mut Again| a.worker.is_some_and(|w| ptr::eq(w, worker));
        let Some(again) = self.making_again.borrow_mut().take_if(mine) else {
            return false;
        };
        graph::no_longer_want_made_again(self);
        let stood = match &*self.state.borrow() {
            State::Ended(s, out) if out.hash() == again.of => Some(*s),
            _ => None, // its inputs changed: it decides for them
        };
        let aborted = matches!(self.last_execution().state, ExecutionState::Aborted(_));
        if stood.is_some_and(|s| aborted || s != status || output.hash() != again.of) {
            self.read(reads.to_vec());
            self.ended(status, output.clone());
        }
        // After that: who can't go on with this output sees another result.
        if !aborted {
            let _ = again.made.send(output.clone());
        }
        self.state_changed();
        true
    }

    /// Its execution to make the output again had to stop, as an input of
    /// its own can't be had as it was: it starts over.
    pub(super) fn make_again_anew(&self, worker: &Worker) {
        if let Some(a) = &mut *self.making_again.borrow_mut()
            && a.worker.is_some_and(|w| ptr::eq(w, worker))
        {
            a.worker = None;
        }
    }

    /// True if nothing will make its output again: the execution hasn't
    /// started, and is behind a failure or for inputs that changed since.
    pub(super) fn cannot_make_again(&'static self) -> bool {
        let waiting = match &*self.making_again.borrow() {
            Some(a) if a.worker.is_none() => a.of,
            _ => return false,
        };
        !self.stands(&waiting) || self.making_again_node().failed()
    }

    /// Who waits for its output made again is told that there is none.
    pub(super) fn give_up_making_again(&'static self) {
        graph::no_longer_want_made_again(self);
        drop(self.making_again.take());
        self.state_changed();
    }

    /// Room for its execution under its tool's limits. One that an output
    /// to be made again needs may take the place of an execution that
    /// waits for contents: those could otherwise hold every place until it
    /// has executed.
    pub(super) fn has_place(&self) -> bool {
        self.tool.has_room()
            || graph::needed_again(self) && self.tool.has_room_beside_waiting()
    }
}

/// A run's output to be made again, as a node: ready when none is.
pub(super) struct AgainNode(pub(super) &'static Run);

impl Node for AgainNode {
    fn ready(&self) -> bool {
        self.0.making_again.borrow().is_none()
    }

    /// What an execution needs, as for a run that must execute.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        if matches!(&*self.0.making_again.borrow(), Some(a) if a.worker.is_none()) {
            self.0.given_nodes(true, each);
            self.0.execution_nodes(each);
        }
    }

    fn failed(&self) -> bool {
        !self.ready()
            && (inputs_failed(self)
                || self.0.continues.is_some_and(|s| s.domain_failed() || s.failed()))
    }

    /// Starts the execution. The engine is asked as for any, for its claim
    /// on the key, but no stored result holds: this is about a file that
    /// isn't there.
    fn advance(&self) -> Step {
        let run = self.0;
        if run.executes_again() {
            return Step::Waits;
        }
        let given = run.given();
        if !given.values_known() || !run.can_execute() {
            return Step::Waits;
        }
        let mut started = None;
        let mut start = || {
            let w = run.start(&given);
            started = Some(w);
            w as &'static dyn Node
        };
        let answer = engine::engine().decide(&run.key(&given), &|_| None, Some(&mut start));
        match answer {
            Answer::Asking(_) => return Step::WaitsOutside,
            Answer::Execute => {}
            _ => return Step::Waits, // another run with its key executes
        }
        if let Some(a) = &mut *run.making_again.borrow_mut() {
            a.worker = started;
        }
        run.state_changed();
        Step::MovedOn
    }
}
