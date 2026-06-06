//! Building per-frame, screen-space stroke primitives with viewport culling.

use whiteboard_core::camera::Camera;
use whiteboard_core::color::Color;
use whiteboard_core::geometry::{Rect, Vec2, Viewport};
use whiteboard_core::stroke::{Stroke, StrokePoint};
use whiteboard_document::scene::{NodeContent, Scene};

/// A stroke ready to draw: a polyline in **screen-local** pixels plus its
/// resolved on-screen width and color. Backend-neutral; the frontend turns this
/// into its own line primitive.
#[derive(Clone, Debug)]
pub struct RenderStroke {
    /// Screen-local points, in order.
    pub points: Vec<Vec2>,
    /// On-screen line width in pixels (pen width scaled by zoom).
    pub width: f32,
    /// Stroke color.
    pub color: Color,
}

/// Transform a single stroke into a [`RenderStroke`].
///
/// Useful for the in-progress stroke, which is not yet part of the scene.
pub fn render_stroke(stroke: &Stroke, camera: &Camera, viewport: Viewport) -> RenderStroke {
    render_points(&stroke.points, stroke.width, stroke.color, camera, viewport)
}

/// Transform a run of points (e.g. an eraser fragment) into a [`RenderStroke`].
fn render_points(
    points: &[StrokePoint],
    width: f32,
    color: Color,
    camera: &Camera,
    viewport: Viewport,
) -> RenderStroke {
    let screen = points
        .iter()
        .map(|p| camera.world_to_screen(p.pos, viewport))
        .collect();
    RenderStroke {
        points: screen,
        // Keep hairlines visible even when zoomed far out.
        width: (width * camera.zoom).max(0.75),
        color,
    }
}

/// Build the list of visible, screen-space strokes for the current frame.
///
/// Nodes whose world-space bounds fall entirely outside the (slightly padded)
/// visible region are culled, so rendering cost tracks what is on screen.
pub fn build_scene_frame(scene: &Scene, camera: &Camera, viewport: Viewport) -> Vec<RenderStroke> {
    let visible = camera.visible_world_rect(viewport).expanded(32.0);
    let mut out = Vec::new();
    for node in scene.nodes() {
        match &node.content {
            NodeContent::Stroke(stroke) => {
                // Cull by bounding box; strokes without bounds (empty) are skipped.
                if let Some(bounds) = stroke.bounds() {
                    if bounds.intersects(&visible) {
                        out.push(render_stroke(stroke, camera, viewport));
                    }
                }
            }
            #[allow(unreachable_patterns)]
            _ => {}
        }
    }
    out
}

/// Like [`build_scene_frame`], but if `eraser` is `Some((path, radius))` the
/// affected strokes are previewed *as cut* — surviving fragments are emitted in
/// place of the original. Used to show the partial eraser live before the change
/// is committed to the document.
pub fn build_scene_frame_erasing(
    scene: &Scene,
    camera: &Camera,
    viewport: Viewport,
    eraser: Option<(&[Vec2], f32)>,
) -> Vec<RenderStroke> {
    // Without an active eraser this is just the normal frame.
    let Some((path, radius)) = eraser else {
        return build_scene_frame(scene, camera, viewport);
    };

    let visible = camera.visible_world_rect(viewport).expanded(32.0);
    let eraser_bounds = path_bounds(path).map(|r| r.expanded(radius));
    let mut out = Vec::new();
    for node in scene.nodes() {
        match &node.content {
            NodeContent::Stroke(stroke) => {
                let Some(bounds) = stroke.bounds() else { continue };
                if !bounds.intersects(&visible) {
                    continue;
                }
                // Only attempt the (relatively costly) cut where the eraser
                // could actually overlap the stroke.
                let cut = eraser_bounds
                    .filter(|eb| bounds.intersects(eb))
                    .and_then(|_| stroke.split_by_eraser(path, radius));
                match cut {
                    Some(runs) => {
                        for run in &runs {
                            if run.len() >= 2 {
                                out.push(render_points(
                                    run,
                                    stroke.width,
                                    stroke.color,
                                    camera,
                                    viewport,
                                ));
                            }
                        }
                    }
                    None => out.push(render_stroke(stroke, camera, viewport)),
                }
            }
            #[allow(unreachable_patterns)]
            _ => {}
        }
    }
    out
}

/// Bounding box of an eraser path, if non-empty.
fn path_bounds(path: &[Vec2]) -> Option<Rect> {
    let mut iter = path.iter().copied();
    let first = iter.next()?;
    let mut min = first;
    let mut max = first;
    for p in iter {
        min = min.min(p);
        max = max.max(p);
    }
    Some(Rect { min, max })
}
