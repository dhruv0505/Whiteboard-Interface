//! The command (operation) abstraction underpinning undo/redo.
//!
//! Following the project's collaboration-oriented design, document changes are
//! modeled as reversible *operations* rather than ad-hoc mutations. A command
//! knows how to [`apply`](Command::apply) itself to some state and how to
//! [`undo`](Command::undo) that change. Concrete commands live in the crate
//! that owns the state they mutate (e.g. `whiteboard-document`), while the
//! generic machinery — this trait and [`crate::history::History`] — lives here.

/// A reversible operation over a piece of state `Self::State`.
///
/// Implementations must guarantee that `undo` exactly reverses a preceding
/// `apply`, and that `apply` can be called again afterwards (to support redo).
pub trait Command {
    /// The state this command mutates.
    type State;

    /// Apply the command to `state`.
    fn apply(&mut self, state: &mut Self::State);

    /// Reverse a previous [`apply`](Command::apply) on `state`.
    fn undo(&mut self, state: &mut Self::State);
}
