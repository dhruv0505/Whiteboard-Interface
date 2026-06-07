//! Geometry predicates for **editing an already-recognized expression**.
//!
//! After a content box has been recognized (its handwriting replaced by typeset
//! math), the user can amend it by writing over or next to it. These pure,
//! scale-independent predicates decide, from world-space bounding boxes alone,
//! whether a freshly drawn stroke should:
//!
//! 1. **begin** an edit of a recognized box — either because it *intersects* the
//!    box (see [`Rect::intersects`]) or, with no intersection, because it sits
//!    *very* close horizontally and overlaps the box vertically
//!    ([`edit_begins_append`]); or
//! 2. **continue** an in-progress edit — close horizontally (a looser bound than
//!    the begin-append case) and overlapping vertically ([`edit_continues`]).
//!
//! When a stroke does neither, the caller submits the accumulated set for
//! re-recognition. The orchestration (which box, the stroke set, revert) lives in
//! the engine; only the geometry lives here, with no GUI dependency.

use whiteboard_core::geometry::Rect;

/// Tunable thresholds for edit begin/continue tests.
///
/// All horizontal distances are expressed as a multiple of the *box height*
/// (≈ the writing height), so detection is zoom-independent and tracks the
/// natural spacing between adjacent symbols.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditConfig {
    /// Max horizontal gap, in box-heights, for a stroke to **continue** an edit
    /// once one is in progress. Roughly "within a symbol-width or so".
    pub h_continue_factor: f32,
    /// Max horizontal gap, in box-heights, for a stroke to **begin** an edit
    /// *without* intersecting the box (the "even closer" appended-symbol case).
    /// Strictly smaller than [`h_continue_factor`](Self::h_continue_factor).
    pub h_begin_factor: f32,
    /// Max vertical gap, in box-heights, still counted as "intersecting
    /// vertically". A small slack absorbs hand jitter around exact overlap.
    pub v_overlap_tol: f32,
}

impl Default for EditConfig {
    fn default() -> Self {
        Self {
            // Tight: a stroke must sit right up against the box to count as part
            // of it, so ordinary writing nearby doesn't get pulled into an edit.
            h_continue_factor: 0.75,
            h_begin_factor: 0.3,
            v_overlap_tol: 0.25,
        }
    }
}

/// Horizontal gap between two rects (0 if they overlap on the x-axis).
fn x_gap(a: Rect, b: Rect) -> f32 {
    (a.min.x - b.max.x).max(b.min.x - a.max.x).max(0.0)
}

/// Vertical gap between two rects (0 if they overlap on the y-axis).
fn y_gap(a: Rect, b: Rect) -> f32 {
    (a.min.y - b.max.y).max(b.min.y - a.max.y).max(0.0)
}

/// True if `stroke` overlaps `bx` vertically, allowing a small slack of
/// `cfg.v_overlap_tol × box_height` so a near-miss still counts.
fn overlaps_vertically(stroke: Rect, bx: Rect, cfg: &EditConfig) -> bool {
    y_gap(stroke, bx) <= cfg.v_overlap_tol * bx.height().max(1.0)
}

/// True if `stroke` is close enough horizontally to `bx` to **continue** an
/// active edit *and* overlaps it vertically.
pub fn edit_continues(stroke: Rect, bx: Rect, cfg: &EditConfig) -> bool {
    overlaps_vertically(stroke, bx, cfg)
        && x_gap(stroke, bx) <= cfg.h_continue_factor * bx.height().max(1.0)
}

/// True if `stroke` should **begin** an edit of `bx` without intersecting it:
/// it sits very close horizontally (the stricter [`EditConfig::h_begin_factor`])
/// and overlaps `bx` vertically — e.g. a symbol appended to the right of the box.
pub fn edit_begins_append(stroke: Rect, bx: Rect, cfg: &EditConfig) -> bool {
    overlaps_vertically(stroke, bx, cfg)
        && x_gap(stroke, bx) <= cfg.h_begin_factor * bx.height().max(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use whiteboard_core::geometry::Vec2;

    /// A box from (x0,y0) to (x1,y1).
    fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
        Rect {
            min: Vec2::new(x0, y0),
            max: Vec2::new(x1, y1),
        }
    }

    // A 100×20 recognized box, y in 0..20.
    fn boxr() -> Rect {
        rect(0.0, 0.0, 100.0, 20.0)
    }

    #[test]
    fn intersecting_stroke_uses_rect_intersects() {
        // A stroke drawn over the box overlaps in both axes.
        let s = rect(40.0, 5.0, 60.0, 15.0);
        assert!(s.intersects(&boxr()));
    }

    #[test]
    fn appended_symbol_just_right_begins_an_edit() {
        // Just past the right edge (gap 4 ≤ 0.3×20=6), same y-band.
        let s = rect(104.0, 2.0, 116.0, 18.0);
        assert!(!s.intersects(&boxr()), "not overlapping the box");
        assert!(edit_begins_append(s, boxr(), &EditConfig::default()));
    }

    #[test]
    fn moderately_far_stroke_continues_but_does_not_begin() {
        // Gap 10: within continue (≤15) but past the strict begin bound (≤6).
        let s = rect(110.0, 2.0, 122.0, 18.0);
        let cfg = EditConfig::default();
        assert!(edit_continues(s, boxr(), &cfg));
        assert!(!edit_begins_append(s, boxr(), &cfg));
    }

    #[test]
    fn vertically_disjoint_stroke_does_not_match() {
        // Horizontally adjacent but well below the box (gap 30 ≫ 0.25×20=5).
        let s = rect(106.0, 50.0, 118.0, 60.0);
        let cfg = EditConfig::default();
        assert!(!edit_begins_append(s, boxr(), &cfg));
        assert!(!edit_continues(s, boxr(), &cfg));
    }

    #[test]
    fn far_stroke_does_not_continue() {
        // Gap 40 ≫ continue bound (30).
        let s = rect(140.0, 2.0, 160.0, 18.0);
        assert!(!edit_continues(s, boxr(), &EditConfig::default()));
    }
}
