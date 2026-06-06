//! The persistent document: a versioned container around the scene graph.

use serde::{Deserialize, Serialize};

use crate::scene::Scene;

/// Current on-disk document format version.
///
/// Bump this when the serialized shape changes; [`crate::persistence`] refuses
/// to load documents written by a *newer* version than it understands.
pub const CURRENT_FORMAT_VERSION: u32 = 1;

/// Free-form, forward-compatible document metadata.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DocumentMetadata {
    /// Optional human-readable title.
    #[serde(default)]
    pub title: String,
}

/// A whiteboard document.
///
/// All spatial data lives in [`Scene`] in world coordinates, so a document is
/// independent of any particular zoom level, window size, or display.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Document {
    /// Format version, for forward/backward compatibility.
    pub format_version: u32,
    /// Document-level metadata.
    #[serde(default)]
    pub metadata: DocumentMetadata,
    /// The scene graph.
    pub scene: Scene,
}

impl Document {
    /// Create an empty document at the current format version.
    pub fn new() -> Self {
        Self {
            format_version: CURRENT_FORMAT_VERSION,
            metadata: DocumentMetadata::default(),
            scene: Scene::new(),
        }
    }
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}
