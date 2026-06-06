//! JSON serialization and deserialization for [`Document`].
//!
//! The format is versioned: loading refuses documents written by a *newer*
//! [`CURRENT_FORMAT_VERSION`] than this build understands, so future expansion
//! is safe.

use std::error::Error;
use std::fmt;

use crate::document::{Document, CURRENT_FORMAT_VERSION};

/// Errors that can occur while saving or loading a document.
#[derive(Debug)]
pub enum PersistError {
    /// Serializing the document to JSON failed.
    Serialize(serde_json::Error),
    /// Parsing JSON into a document failed.
    Deserialize(serde_json::Error),
    /// The document was written by a newer, unsupported format version.
    UnsupportedVersion {
        found: u32,
        supported: u32,
    },
}

impl fmt::Display for PersistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PersistError::Serialize(e) => write!(f, "failed to serialize document: {e}"),
            PersistError::Deserialize(e) => write!(f, "failed to parse document: {e}"),
            PersistError::UnsupportedVersion { found, supported } => write!(
                f,
                "unsupported document version {found} (this build supports up to {supported})"
            ),
        }
    }
}

impl Error for PersistError {}

/// Serialize a document to a pretty-printed JSON string.
pub fn to_json(document: &Document) -> Result<String, PersistError> {
    serde_json::to_string_pretty(document).map_err(PersistError::Serialize)
}

/// Parse a document from a JSON string, validating its format version.
pub fn from_json(json: &str) -> Result<Document, PersistError> {
    let document: Document = serde_json::from_str(json).map_err(PersistError::Deserialize)?;
    if document.format_version > CURRENT_FORMAT_VERSION {
        return Err(PersistError::UnsupportedVersion {
            found: document.format_version,
            supported: CURRENT_FORMAT_VERSION,
        });
    }
    Ok(document)
}
