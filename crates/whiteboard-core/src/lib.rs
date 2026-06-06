//! # whiteboard-core
//!
//! Foundational, **GUI-framework independent** types shared across the whiteboard
//! engine. Nothing in this crate may depend on egui, winit, a windowing system,
//! or any OS-specific API, so it can eventually be compiled for `wasm32` and
//! reused by alternative (tablet / web) frontends.
//!
//! Modules:
//! * [`geometry`] – 2D vectors, rectangles and the viewport descriptor.
//! * [`color`] – a backend-neutral RGBA color.
//! * [`ids`] – stable identifiers and an id generator.
//! * [`stroke`] – vector stroke data (never pixels) and pen style.
//! * [`camera`] – pan/zoom state plus world↔screen coordinate transforms.
//! * [`input`] – device-neutral pointer/scroll input abstraction.
//! * [`command`] / [`history`] – generic operation + undo/redo machinery.

pub mod camera;
pub mod color;
pub mod command;
pub mod geometry;
pub mod history;
pub mod ids;
pub mod input;
pub mod stroke;
pub mod tool;

pub use camera::Camera;
pub use color::Color;
pub use command::Command;
pub use geometry::{Rect, Vec2, Viewport};
pub use history::History;
pub use ids::{IdGenerator, NodeId, StrokeId};
pub use input::{InputEvent, PointerButton, PointerDevice, PointerEvent, PointerPhase};
pub use stroke::{Stroke, StrokePoint, StrokeStyle};
pub use tool::Tool;
