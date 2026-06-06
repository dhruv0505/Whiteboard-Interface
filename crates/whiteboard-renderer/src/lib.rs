//! # whiteboard-renderer
//!
//! GUI-independent rendering preparation. Given a [`Scene`], a [`Camera`] and a
//! [`Viewport`], it produces backend-neutral, screen-space primitives that any
//! frontend can draw. It performs the two jobs that must not live in the UI:
//!
//! * **Viewport culling** — skip nodes outside the visible world region so cost
//!   scales with what's on screen, not with the thousands of strokes on disk.
//! * **World→screen transform** — convert vector geometry into screen-local
//!   polylines (and an adaptive background grid for the infinite-canvas feel).
//!
//! The frontend only maps these primitives onto its own draw calls; egui (or a
//! future wgpu/web backend) handles the final tessellation/rasterization.

mod frame;
mod grid;

pub use frame::{build_scene_frame, build_scene_frame_erasing, render_stroke, RenderStroke};
pub use grid::{build_grid, GridLine};
