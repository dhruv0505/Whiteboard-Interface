//! # whiteboard-document
//!
//! The **GUI-independent document engine**. It owns the persistent document
//! model (a unified scene graph), the undo/redo command set, JSON persistence,
//! and the [`Engine`] facade that turns abstract [input](whiteboard_core::input)
//! into reversible operations.
//!
//! Frontends drive the engine and render its state; they contain no business
//! logic. This crate has no GUI dependencies and is `wasm32`-friendly.

pub mod command;
pub mod document;
pub mod engine;
pub mod persistence;
pub mod scene;

pub use command::DocumentCommand;
pub use document::{Document, DocumentMetadata, CURRENT_FORMAT_VERSION};
pub use engine::Engine;
pub use persistence::PersistError;
pub use scene::{NodeContent, Scene, SceneNode};
