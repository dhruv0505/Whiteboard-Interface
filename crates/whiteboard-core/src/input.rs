//! Device-neutral input abstraction.
//!
//! Frontends translate their platform events (mouse today; touch, stylus and
//! tablet pen later) into these types and feed them to the engine. The engine
//! never sees egui/winit event types, which keeps interaction logic in the core
//! and the frontend thin.
//!
//! Positions are **screen-local** pixels (origin at the top-left of the drawing
//! surface). The engine converts them to world space via the camera.

use crate::geometry::Vec2;

/// The physical input device that produced an event.
///
/// Only [`PointerDevice::Mouse`] is emitted by the current frontend, but the
/// engine is written to handle the others so stylus/tablet support is additive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerDevice {
    Mouse,
    Touch,
    /// A stylus / pen tip.
    Pen,
    /// The eraser end of a stylus.
    Eraser,
}

/// Which logical button a pointer event concerns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerButton {
    /// Left mouse button / primary touch / pen tip — draws.
    Primary,
    /// Middle mouse button — pans.
    Middle,
    /// Right mouse button — reserved for future context actions.
    Secondary,
}

/// The lifecycle phase of a pointer interaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerPhase {
    /// The button/contact went down.
    Begin,
    /// The pointer moved (or is held) during an interaction.
    Update,
    /// The button/contact was released.
    End,
}

/// A single pointer event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerEvent {
    pub device: PointerDevice,
    pub button: PointerButton,
    pub phase: PointerPhase,
    /// Screen-local position in pixels.
    pub position: Vec2,
    /// Normalized pressure in `0.0..=1.0` (`1.0` when unsupported).
    pub pressure: f32,
}

/// A high-level input event consumed by the engine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InputEvent {
    /// A pointer (mouse/touch/pen) event.
    Pointer(PointerEvent),
    /// A wheel / trackpad scroll, interpreted as zoom by the engine.
    Scroll {
        /// Vertical scroll amount (positive = zoom in).
        delta: f32,
        /// Screen-local cursor position to zoom around.
        position: Vec2,
    },
}

impl InputEvent {
    /// Convenience constructor for a pointer event.
    pub fn pointer(
        device: PointerDevice,
        button: PointerButton,
        phase: PointerPhase,
        position: Vec2,
        pressure: f32,
    ) -> Self {
        InputEvent::Pointer(PointerEvent {
            device,
            button,
            phase,
            position,
            pressure,
        })
    }
}
