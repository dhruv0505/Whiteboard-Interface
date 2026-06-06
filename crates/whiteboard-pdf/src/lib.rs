//! # whiteboard-pdf (stub)
//!
//! Placeholder for PDF loading, rendering and caching. **Nothing here is
//! implemented yet** — the crate exists to fix the architectural seam so that,
//! when PDF support lands, it slots in without disturbing the core engine.
//!
//! The intended design:
//! * A PDF, once loaded, contributes one or more pages to the document.
//! * Each page becomes a node in the unified scene graph (a future
//!   `NodeContent::PdfPage` variant), positioned in **world space** like any
//!   other object, so strokes and annotations can overlay it naturally.
//! * Rasterization is cached per (page, zoom bucket) and produced off the hot
//!   path; the engine/document never depend on this crate.

use serde::{Deserialize, Serialize};

use whiteboard_core::geometry::Vec2;

/// A handle identifying a loaded PDF source (future: index into a document's
/// attached-resources table).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PdfSourceId(pub u64);

/// Lightweight, serializable description of a PDF page placed in the scene.
///
/// This is the shape a future `NodeContent::PdfPage` variant would carry. It
/// stores only world-space placement and a reference to the source — never
/// pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PdfPagePlacement {
    /// Which loaded PDF this page belongs to.
    pub source: PdfSourceId,
    /// Zero-based page index within the source.
    pub page_index: u32,
    /// Top-left position of the page in world space.
    pub origin: Vec2,
    /// Page size in world units.
    pub size: Vec2,
}

/// Backend abstraction for turning PDF pages into cached raster tiles.
///
/// Implementations will live behind this trait so the renderer/frontend can
/// remain backend-agnostic. Intentionally minimal until implemented.
pub trait PdfBackend {
    /// Number of pages in the given source.
    fn page_count(&self, source: PdfSourceId) -> usize;
}
