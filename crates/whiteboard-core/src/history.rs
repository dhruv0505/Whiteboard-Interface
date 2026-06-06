//! Generic undo/redo stack built on the [`Command`] trait.
//!
//! `History<C>` is intentionally agnostic about *what* it is editing: it works
//! for any command type, so the same machinery serves strokes today and PDF or
//! annotation edits later.

use crate::command::Command;

/// Default maximum number of retained undo steps.
pub const DEFAULT_HISTORY_LIMIT: usize = 512;

/// An undo/redo manager holding executed and undone commands.
pub struct History<C: Command> {
    undo_stack: Vec<C>,
    redo_stack: Vec<C>,
    limit: usize,
}

impl<C: Command> History<C> {
    /// Create a history with the [`DEFAULT_HISTORY_LIMIT`].
    pub fn new() -> Self {
        Self::with_limit(DEFAULT_HISTORY_LIMIT)
    }

    /// Create a history retaining at most `limit` undo steps.
    pub fn with_limit(limit: usize) -> Self {
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            limit: limit.max(1),
        }
    }

    /// Apply `command` to `state`, record it for undo, and clear the redo stack.
    pub fn execute(&mut self, mut command: C, state: &mut C::State) {
        command.apply(state);
        self.push_executed(command);
    }

    /// Record a command that has *already* been applied to the state, without
    /// applying it again. Useful when a change was performed incrementally
    /// (e.g. an eraser drag) and only the resulting reversible command is known
    /// at commit time. Clears the redo stack and enforces the history limit.
    pub fn push_executed(&mut self, command: C) {
        self.undo_stack.push(command);
        self.redo_stack.clear();
        // Bound memory usage by discarding the oldest entries.
        if self.undo_stack.len() > self.limit {
            let overflow = self.undo_stack.len() - self.limit;
            self.undo_stack.drain(0..overflow);
        }
    }

    /// Undo the most recent command, if any. Returns `true` if a step was undone.
    pub fn undo(&mut self, state: &mut C::State) -> bool {
        if let Some(mut command) = self.undo_stack.pop() {
            command.undo(state);
            self.redo_stack.push(command);
            true
        } else {
            false
        }
    }

    /// Redo the most recently undone command, if any. Returns `true` on success.
    pub fn redo(&mut self, state: &mut C::State) -> bool {
        if let Some(mut command) = self.redo_stack.pop() {
            command.apply(state);
            self.undo_stack.push(command);
            true
        } else {
            false
        }
    }

    /// Whether there is anything to undo.
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// Whether there is anything to redo.
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Discard all recorded history (e.g. after loading a new document).
    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }
}

impl<C: Command> Default for History<C> {
    fn default() -> Self {
        Self::new()
    }
}
