//! The active editing tool / interaction mode.
//!
//! Which tool is active changes how the **primary** pointer button behaves. It
//! is GUI-independent state owned by the engine; the frontend merely offers a
//! way to select it.

use serde::{Deserialize, Serialize};

/// What the primary pointer button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tool {
    /// Draw freehand strokes.
    Pen,
    /// Erase whole strokes touched by the cursor.
    Eraser,
    /// Erase only the part of a stroke the eraser passes over, splitting the
    /// stroke into the surviving fragments.
    AreaEraser,
    /// Lasso-select a region of strokes, then move, scale, or delete them.
    Lasso,
    /// "No pen" navigation mode: drag the canvas (pan) with the primary button.
    Hand,
}

impl Default for Tool {
    fn default() -> Self {
        Tool::Pen
    }
}
