//! Equals-sign (`=`) detection from raw vector strokes.
//!
//! This is the first concrete shape recognizer. Like everything in this crate it
//! consumes [`Stroke`] data directly (never a rasterized image) and has no GUI
//! dependencies, so it can run on any frontend or off the hot path in the
//! background.
//!
//! ## What counts as an equals sign
//!
//! Two strokes drawn **back to back** (chronologically adjacent) that are:
//!
//! 1. each *mostly horizontal* — judged from the stroke's slope **and** its
//!    bounding-box height relative to its width, so a bowed or wobbly line is
//!    still accepted as long as it doesn't stray far from horizontal;
//! 2. *one above the other* and horizontally overlapping (stacked, not side by
//!    side);
//! 3. *about the same length*; and
//! 4. bounded together by a box whose height-to-width ratio is roughly **1:2**.

use whiteboard_core::geometry::{Rect, Vec2};
use whiteboard_core::ids::StrokeId;
use whiteboard_core::stroke::Stroke;

/// Tunable thresholds for [`detect_equals_pair`] / [`detect_equals`].
///
/// All ratios are dimensionless so detection is scale- (and therefore zoom-)
/// independent. [`EqualsConfig::default`] holds values tuned for freehand mouse
/// and stylus input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqualsConfig {
    /// Maximum absolute slope (`|dy/dx|` between a line's endpoints) for it to
    /// count as horizontal. `0.30` ≈ 17°.
    pub max_slope: f32,
    /// Maximum of a line's bounding-box height divided by its width. Catches
    /// lines whose endpoints align but that bow heavily in the middle.
    pub max_height_ratio: f32,
    /// Minimum `shorter_width / longer_width` of the two lines ("same length").
    pub min_length_ratio: f32,
    /// Minimum horizontal overlap of the two lines, as a fraction of the
    /// narrower line's width. Ensures the bars are stacked, not side by side.
    pub min_x_overlap_ratio: f32,
    /// Minimum height-to-width ratio of the combined bounding box.
    pub min_aspect: f32,
    /// Maximum height-to-width ratio of the combined bounding box. Together with
    /// [`min_aspect`](Self::min_aspect) this brackets the target ≈ `0.5` (1:2).
    pub max_aspect: f32,
    /// Maximum height of either individual bar as a fraction of the combined
    /// box height. The bars of an `=` are thin; a tall stroke (e.g. a digit)
    /// that happens to sit above/below a bar is rejected by this.
    pub max_bar_height_ratio: f32,
}

impl Default for EqualsConfig {
    fn default() -> Self {
        Self {
            max_slope: 0.50,        // ≈27° — freehand lines often drift a bit
            max_height_ratio: 0.40, // allows noticeably bowed/wobbly bars
            min_length_ratio: 0.30, // one bar can be ~30% as wide as the other
            min_x_overlap_ratio: 0.25, // only 25% overlap required
            min_aspect: 0.15,       // bars can be drawn quite close together
            max_aspect: 0.90,       // bars can be drawn farther apart
            max_bar_height_ratio: 0.35, // each bar must be thin vs the whole sign
        }
    }
}

/// A detected equals sign: the two strokes that form it and the box enclosing
/// both (the x–y extrema of all their points, in world space).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqualsMatch {
    /// The upper bar (smaller center `y`).
    pub top: StrokeId,
    /// The lower bar (larger center `y`).
    pub bottom: StrokeId,
    /// World-space box around both bars.
    pub bounds: Rect,
}

/// The bounded region of content that preceded one detected equals sign.
///
/// Each time an `=` is recognized, a `ContentBox` is produced for the strokes
/// drawn since the *previous* equals sign (or the start of the session). These
/// accumulate in the engine so the frontend can draw a box around each
/// semantically distinct "thing written before a `=`".
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContentBox {
    /// World-space bounding box (x–y extrema) of the strokes in this group.
    pub bounds: Rect,
}

/// Geometry of a single stroke relevant to horizontal-line testing.
#[derive(Clone, Copy)]
struct LineMetrics {
    bounds: Rect,
    center: Vec2,
    width: f32,
    height: f32,
    /// `|dy/dx|` between the first and last sampled points.
    slope: f32,
}

impl LineMetrics {
    /// Compute metrics from a stroke's raw points. Returns `None` for strokes
    /// with fewer than two points (a dot is not a line).
    fn from_stroke(stroke: &Stroke) -> Option<Self> {
        let (first, last) = match stroke.points.as_slice() {
            [] | [_] => return None,
            [first, .., last] => (first.pos, last.pos),
        };

        let mut min = stroke.points[0].pos;
        let mut max = min;
        for p in &stroke.points {
            min = min.min(p.pos);
            max = max.max(p.pos);
        }
        let bounds = Rect { min, max };
        let width = bounds.width();
        let height = bounds.height();

        let dx = (last.x - first.x).abs();
        let dy = (last.y - first.y).abs();
        // Treat a vertical (or near-zero-width) stroke as maximally sloped so it
        // is rejected by the horizontal test rather than dividing by ~zero.
        let slope = if dx <= f32::EPSILON {
            f32::INFINITY
        } else {
            dy / dx
        };

        Some(Self {
            bounds,
            center: (min + max) * 0.5,
            width,
            height,
            slope,
        })
    }

    /// True if the line is "mostly horizontal" per slope and height-vs-width.
    fn is_horizontal(&self, cfg: &EqualsConfig) -> bool {
        self.width > f32::EPSILON
            && self.slope <= cfg.max_slope
            && self.height <= cfg.max_height_ratio * self.width
    }
}

/// Test whether two chronologically adjacent strokes form an equals sign.
///
/// `a` and `b` are passed in draw order; the result labels them by vertical
/// position (`top`/`bottom`), not by draw order. Returns `None` if any criterion
/// in [the module docs](self) fails.
pub fn detect_equals_pair(a: &Stroke, b: &Stroke, cfg: &EqualsConfig) -> Option<EqualsMatch> {
    let ma = LineMetrics::from_stroke(a)?;
    let mb = LineMetrics::from_stroke(b)?;

    // 1. Both bars must be mostly horizontal.
    if !ma.is_horizontal(cfg) || !mb.is_horizontal(cfg) {
        return None;
    }

    // 2. Similar length.
    let (shorter, longer) = (ma.width.min(mb.width), ma.width.max(mb.width));
    if longer <= f32::EPSILON || shorter / longer < cfg.min_length_ratio {
        return None;
    }

    // 3. Stacked: they must overlap horizontally...
    let x_overlap = (ma.bounds.max.x.min(mb.bounds.max.x) - ma.bounds.min.x.max(mb.bounds.min.x))
        .max(0.0);
    if x_overlap < cfg.min_x_overlap_ratio * shorter {
        return None;
    }

    // ...one clearly above the other (centers separated vertically).
    if (ma.center.y - mb.center.y).abs() <= f32::EPSILON {
        return None;
    }

    // 4. Combined box must be ~1:2 (height:width).
    let bounds = Rect {
        min: ma.bounds.min.min(mb.bounds.min),
        max: ma.bounds.max.max(mb.bounds.max),
    };
    let (w, h) = (bounds.width(), bounds.height());
    if w <= f32::EPSILON {
        return None;
    }
    let aspect = h / w;
    if aspect < cfg.min_aspect || aspect > cfg.max_aspect {
        return None;
    }

    // 5. Each bar must be thin relative to the whole sign — rejects a tall
    // stroke (like a digit) masquerading as a bar.
    let max_bar_h = cfg.max_bar_height_ratio * h;
    if ma.height > max_bar_h || mb.height > max_bar_h {
        return None;
    }

    // Label by vertical position (smaller y = top).
    let (top, bottom) = if ma.center.y <= mb.center.y {
        (a.id, b.id)
    } else {
        (b.id, a.id)
    };
    Some(EqualsMatch {
        top,
        bottom,
        bounds,
    })
}

/// Scan a chronologically ordered slice of strokes for equals signs, testing
/// every adjacent (back-to-back) pair.
///
/// A stroke is never reused: once a pair `(i, i+1)` matches, scanning resumes at
/// `i + 2` so three stacked bars don't yield two overlapping matches.
pub fn detect_equals(strokes: &[Stroke], cfg: &EqualsConfig) -> Vec<EqualsMatch> {
    let mut matches = Vec::new();
    let mut i = 0;
    while i + 1 < strokes.len() {
        if let Some(m) = detect_equals_pair(&strokes[i], &strokes[i + 1], cfg) {
            matches.push(m);
            i += 2;
        } else {
            i += 1;
        }
    }
    matches
}

#[cfg(test)]
mod tests {
    use super::*;
    use whiteboard_core::color::Color;
    use whiteboard_core::ids::NodeId;
    use whiteboard_core::stroke::StrokePoint;

    /// Build a stroke from world-space points.
    fn stroke(id: u64, pts: &[(f32, f32)]) -> Stroke {
        Stroke {
            id: NodeId(id),
            points: pts
                .iter()
                .map(|&(x, y)| StrokePoint::new(Vec2::new(x, y)))
                .collect(),
            width: 2.0,
            color: Color::BLACK,
        }
    }

    fn line(id: u64, x0: f32, x1: f32, y: f32) -> Stroke {
        stroke(id, &[(x0, y), (x1, y)])
    }

    #[test]
    fn rejects_a_tall_stroke_as_a_bar() {
        // A thin bar above, and below it a wide stroke that is flat by its
        // endpoints (so it passes the slope/aspect tests) but tall in its
        // bounding box — like a digit. It's too tall to be a thin equals bar.
        let bar = line(1, 0.0, 200.0, -10.0);
        let tall = stroke(2, &[(0.0, 30.0), (100.0, 0.0), (200.0, 30.0), (100.0, 60.0)]);
        assert!(detect_equals_pair(&bar, &tall, &EqualsConfig::default()).is_none());
    }

    #[test]
    fn detects_a_clean_equals_sign() {
        // Two 100-wide bars, 25 apart → combined box 100×25, aspect 0.25.
        let top = line(1, 0.0, 100.0, 0.0);
        let bottom = line(2, 0.0, 100.0, 25.0);
        let m = detect_equals_pair(&top, &bottom, &EqualsConfig::default())
            .expect("should detect");
        assert_eq!(m.top, NodeId(1));
        assert_eq!(m.bottom, NodeId(2));
        assert_eq!(m.bounds, Rect { min: Vec2::new(0.0, 0.0), max: Vec2::new(100.0, 25.0) });
    }

    #[test]
    fn labels_top_and_bottom_by_position_not_draw_order() {
        // Draw the lower bar first.
        let drawn_first = line(1, 0.0, 100.0, 25.0);
        let drawn_second = line(2, 0.0, 100.0, 0.0);
        let m = detect_equals_pair(&drawn_first, &drawn_second, &EqualsConfig::default())
            .expect("should detect");
        assert_eq!(m.top, NodeId(2));
        assert_eq!(m.bottom, NodeId(1));
    }

    #[test]
    fn accepts_a_slightly_wavy_bar() {
        // Endpoints level, small mid-bow: still mostly horizontal.
        let top = stroke(1, &[(0.0, 0.0), (50.0, 6.0), (100.0, 0.0)]);
        let bottom = line(2, 0.0, 100.0, 25.0);
        assert!(detect_equals_pair(&top, &bottom, &EqualsConfig::default()).is_some());
    }

    #[test]
    fn rejects_a_steep_line() {
        let top = line(1, 0.0, 100.0, 0.0);
        // 60-unit rise over 100 → slope 0.6, well past the threshold.
        let bottom = stroke(2, &[(0.0, 25.0), (100.0, 85.0)]);
        assert!(detect_equals_pair(&top, &bottom, &EqualsConfig::default()).is_none());
    }

    #[test]
    fn rejects_too_tall_a_box() {
        // Bars 100 wide but 110 apart → aspect 1.1, well above the max.
        let top = line(1, 0.0, 100.0, 0.0);
        let bottom = line(2, 0.0, 100.0, 110.0);
        assert!(detect_equals_pair(&top, &bottom, &EqualsConfig::default()).is_none());
    }

    #[test]
    fn rejects_a_single_long_bar_split_in_aspect() {
        // Too flat: 100 wide, 5 apart → aspect 0.05, below min.
        let top = line(1, 0.0, 100.0, 0.0);
        let bottom = line(2, 0.0, 100.0, 5.0);
        assert!(detect_equals_pair(&top, &bottom, &EqualsConfig::default()).is_none());
    }

    #[test]
    fn rejects_mismatched_lengths() {
        let top = line(1, 0.0, 100.0, 0.0);
        let bottom = line(2, 0.0, 20.0, 25.0); // only 20% as long — below the 30% threshold
        assert!(detect_equals_pair(&top, &bottom, &EqualsConfig::default()).is_none());
    }

    #[test]
    fn rejects_side_by_side_bars() {
        // Same y-band but no horizontal overlap → not stacked.
        let a = line(1, 0.0, 100.0, 0.0);
        let b = line(2, 140.0, 240.0, 25.0);
        assert!(detect_equals_pair(&a, &b, &EqualsConfig::default()).is_none());
    }

    #[test]
    fn rejects_a_dot() {
        let dot = stroke(1, &[(0.0, 0.0)]);
        let bar = line(2, 0.0, 100.0, 25.0);
        assert!(detect_equals_pair(&dot, &bar, &EqualsConfig::default()).is_none());
    }

    #[test]
    fn scan_finds_one_match_and_skips_consumed_strokes() {
        let strokes = vec![
            line(1, 0.0, 100.0, 0.0),
            line(2, 0.0, 100.0, 25.0),
            line(3, 0.0, 100.0, 50.0),
        ];
        // (1,2) matches and is consumed; stroke 3 has no partner left.
        let found = detect_equals(&strokes, &EqualsConfig::default());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].top, NodeId(1));
        assert_eq!(found[0].bottom, NodeId(2));
    }
}
