//! [`Value`]: what a run depends on that isn't a file.

use alloc::string::String;

use purebin_graph::Node;

/// A value a run depends on as a whole, given to its tool with
/// [`Tool::depends_on`](crate::Tool::depends_on): the state of the world
/// ([`world`](crate::world())), what a server on a port answers
/// (`purebin_net`'s `Net::serving`). The program doesn't see it. It's
/// part of the run's key, so a run executes, or is answered from the
/// cache, for the value as it is, whatever the program reads.
///
/// As a node it's ready when a program may rely on it: a run is decided
/// once the value is known, and executes once it's also ready.
pub trait Value: Node {
    /// The value now: the same exactly when what it stands for is. `None`
    /// while it isn't known; it must be known once the node is ready. A
    /// change is a change from outside the graph
    /// ([`purebin_machine::subsystem::changed`]), unless it comes from
    /// the node's inputs.
    fn value(&self) -> Option<String>;
}
