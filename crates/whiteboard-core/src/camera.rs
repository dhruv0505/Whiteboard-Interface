//! Camera abstraction: the single source of truth for the world↔screen mapping.
//!
//! The camera stores only *document-independent view state* (the world point at
//! the center of the surface, and a zoom factor). Because every coordinate
//! transform flows through here, input mapping and rendering can never disagree
//! about where world space lands on screen.
//!
//! The mapping (with `c = viewport.center()`):
//! ```text
//! screen = (world - position) * zoom + c
//! world  = (screen - c) / zoom + position
//! ```

use serde::{Deserialize, Serialize};

use crate::geometry::{Rect, Vec2, Viewport};

/// Smallest allowed zoom factor (far out) — 20 %.
pub const MIN_ZOOM: f32 = 0.20;
/// Largest allowed zoom factor (close in) — 200 %.
pub const MAX_ZOOM: f32 = 2.0;

/// Pan/zoom state for an infinite canvas.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Camera {
    /// World-space point displayed at the center of the viewport.
    pub position: Vec2,
    /// Pixels-per-world-unit scale factor.
    pub zoom: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            position: Vec2::ZERO,
            zoom: 1.0,
        }
    }
}

impl Camera {
    /// Map a world-space point to screen-local pixels for `viewport`.
    #[inline]
    pub fn world_to_screen(&self, world: Vec2, viewport: Viewport) -> Vec2 {
        (world - self.position) * self.zoom + viewport.center()
    }

    /// Map a screen-local pixel position back to world space for `viewport`.
    #[inline]
    pub fn screen_to_world(&self, screen: Vec2, viewport: Viewport) -> Vec2 {
        (screen - viewport.center()) / self.zoom + self.position
    }

    /// Pan the view by a screen-space delta (e.g. a mouse drag), keeping the
    /// gesture 1:1 with the cursor regardless of zoom.
    #[inline]
    pub fn pan_by_screen(&mut self, delta_screen: Vec2) {
        self.position -= delta_screen / self.zoom;
    }

    /// Zoom by `factor` while keeping the world point currently under
    /// `screen_anchor` fixed on screen (cursor-centered zoom).
    pub fn zoom_around(&mut self, screen_anchor: Vec2, factor: f32, viewport: Viewport) {
        let world_anchor = self.screen_to_world(screen_anchor, viewport);
        self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        // Re-derive position so `world_anchor` maps back to `screen_anchor`.
        self.position = world_anchor - (screen_anchor - viewport.center()) / self.zoom;
    }

    /// The region of world space currently visible in `viewport`.
    /// Used by the renderer for culling.
    pub fn visible_world_rect(&self, viewport: Viewport) -> Rect {
        let top_left = self.screen_to_world(Vec2::ZERO, viewport);
        let bottom_right = self.screen_to_world(viewport.size(), viewport);
        Rect::from_corners(top_left, bottom_right)
    }

    /// Reset to the default origin and 1:1 zoom.
    pub fn reset(&mut self) {
        *self = Camera::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: Vec2, b: Vec2) -> bool {
        a.distance(b) < 1e-3
    }

    #[test]
    fn world_screen_round_trip() {
        let mut cam = Camera::default();
        cam.position = Vec2::new(12.0, -7.0);
        cam.zoom = 2.5;
        let vp = Viewport::new(800.0, 600.0);
        let world = Vec2::new(40.0, 33.0);
        let screen = cam.world_to_screen(world, vp);
        assert!(approx(cam.screen_to_world(screen, vp), world));
    }

    #[test]
    fn zoom_keeps_anchor_fixed() {
        let mut cam = Camera::default();
        let vp = Viewport::new(1000.0, 800.0);
        let anchor = Vec2::new(200.0, 150.0);
        let before = cam.screen_to_world(anchor, vp);
        cam.zoom_around(anchor, 1.8, vp);
        let after = cam.screen_to_world(anchor, vp);
        // The world point under the cursor must not move.
        assert!(approx(before, after));
        assert!((cam.zoom - 1.8).abs() < 1e-4);
    }

    #[test]
    fn zoom_is_clamped() {
        let mut cam = Camera::default();
        let vp = Viewport::new(100.0, 100.0);
        cam.zoom_around(vp.center(), 1e9, vp);
        assert_eq!(cam.zoom, MAX_ZOOM);
        cam.zoom_around(vp.center(), 1e-9, vp);
        assert_eq!(cam.zoom, MIN_ZOOM);
    }
}
