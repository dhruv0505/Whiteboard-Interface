//! An adaptive background grid that reinforces the infinite-canvas feel.
//!
//! Grid spacing is chosen in world space and adapted to the zoom level so the
//! on-screen spacing stays within a comfortable pixel range as the user zooms.

use whiteboard_core::camera::Camera;
use whiteboard_core::geometry::{Vec2, Viewport};

/// A single grid line segment in **screen-local** pixels.
#[derive(Clone, Copy, Debug)]
pub struct GridLine {
    pub from: Vec2,
    pub to: Vec2,
}

/// Target on-screen spacing band, in pixels. Spacing is doubled/halved (in
/// world space) until the projected spacing lands inside this range.
const MIN_SCREEN_SPACING: f32 = 24.0;
const MAX_SCREEN_SPACING: f32 = 96.0;

/// Build the visible grid lines for the current view.
///
/// `base_world_spacing` is the spacing (in world units) at 1:1 zoom; it is then
/// adapted to the current zoom. Returns vertical and horizontal segments in
/// screen-local coordinates.
pub fn build_grid(camera: &Camera, viewport: Viewport, base_world_spacing: f32) -> Vec<GridLine> {
    if viewport.width <= 0.0 || viewport.height <= 0.0 || camera.zoom <= 0.0 {
        return Vec::new();
    }

    // Adapt spacing so projected (screen) spacing sits in the target band.
    let mut spacing = base_world_spacing.max(f32::EPSILON);
    // Guard the loops so extreme zooms can't spin indefinitely.
    let mut guard = 0;
    while spacing * camera.zoom < MIN_SCREEN_SPACING && guard < 64 {
        spacing *= 2.0;
        guard += 1;
    }
    guard = 0;
    while spacing * camera.zoom > MAX_SCREEN_SPACING && guard < 64 {
        spacing *= 0.5;
        guard += 1;
    }

    let world = camera.visible_world_rect(viewport);
    let mut lines = Vec::new();

    // Vertical lines (constant world x).
    let mut x = (world.min.x / spacing).floor() * spacing;
    while x <= world.max.x {
        let top = camera.world_to_screen(Vec2::new(x, world.min.y), viewport);
        let bottom = camera.world_to_screen(Vec2::new(x, world.max.y), viewport);
        lines.push(GridLine {
            from: top,
            to: bottom,
        });
        x += spacing;
    }

    // Horizontal lines (constant world y).
    let mut y = (world.min.y / spacing).floor() * spacing;
    while y <= world.max.y {
        let left = camera.world_to_screen(Vec2::new(world.min.x, y), viewport);
        let right = camera.world_to_screen(Vec2::new(world.max.x, y), viewport);
        lines.push(GridLine {
            from: left,
            to: right,
        });
        y += spacing;
    }

    lines
}
