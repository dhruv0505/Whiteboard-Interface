//! Stable identifiers for scene objects.
//!
//! A single monotonic [`NodeId`] space is used for every kind of scene object
//! (strokes today; images, PDF pages and annotations later) so that the scene
//! graph can address any node uniformly.

use serde::{Deserialize, Serialize};

/// Identifier for a node in the scene graph.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
pub struct NodeId(pub u64);

/// Alias used where the value is known to identify a stroke. Kept distinct in
/// naming (per the engine's data model) while sharing the underlying id space.
pub type StrokeId = NodeId;

/// Generates unique, monotonically increasing [`NodeId`]s.
///
/// The counter is serialized with the document so that ids remain unique across
/// save/load cycles.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IdGenerator {
    next: u64,
}

impl IdGenerator {
    /// Create a generator starting at id `1` (id `0` is reserved/unused).
    pub fn new() -> Self {
        Self { next: 1 }
    }

    /// Allocate the next unique id.
    pub fn next_id(&mut self) -> NodeId {
        let id = NodeId(self.next);
        self.next += 1;
        id
    }
}

impl Default for IdGenerator {
    fn default() -> Self {
        Self::new()
    }
}
