//! Fraction-bar detection.
//!
//! A fraction is recognized by its **bar**: a long, mostly-horizontal stroke
//! that divides content directly above it (the numerator) from content directly
//! below it (the denominator). Unlike an equals sign — two parallel bars with
//! nothing between them — a fraction bar has strokes on *both* vertical sides
//! that sit close to it, overlap it horizontally, and that it spans.
//!
//! The "adjacent" and "spans" requirements keep ordinary multi-line writing
//! (where one line simply sits below another, with no dividing rule between
//! them) from being mistaken for a fraction.

use whiteboard_core::ids::NodeId;
use whiteboard_core::stroke::Stroke;

/// Tunable thresholds for [`is_fraction_bar`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FractionConfig {
    /// Maximum `|dy/dx|` between the bar's endpoints (must be near-horizontal).
    pub max_slope: f32,
    /// Maximum bar bounding-box height / width (must be a flat, long rule).
    pub max_height_ratio: f32,
    /// Minimum horizontal overlap between the bar and a candidate numerator/
    /// denominator stroke, as a fraction of the narrower of the two widths.
    pub min_x_overlap_ratio: f32,
    /// How close (vertically) the numerator/denominator must sit to the bar, as
    /// a multiple of that content's own height. Keeps a far next line from
    /// counting as a denominator.
    pub max_adjacent_gap: f32,
    /// The bar must be at least this fraction as wide as the numerator's and the
    /// denominator's horizontal extent — i.e. it actually spans them.
    pub min_span_ratio: f32,
}

impl Default for FractionConfig {
    fn default() -> Self {
        Self {
            // Lenient defaults so a roughly-horizontal hand-drawn rule still
            // reads as a fraction divider.
            max_slope: 0.45,
            max_height_ratio: 0.30,
            min_x_overlap_ratio: 0.20,
            max_adjacent_gap: 4.0,
            min_span_ratio: 0.55,
        }
    }
}

/// True if `bar` is a fraction bar (see [`fraction_members`]).
pub fn is_fraction_bar(bar: &Stroke, others: &[&Stroke], cfg: &FractionConfig) -> bool {
    fraction_members(bar, others, cfg).is_some()
}

/// If `bar` is a fraction bar, return the ids of all strokes that make up the
/// fraction — the bar plus the numerator strokes (adjacent above) and the
/// denominator strokes (adjacent below) — so the whole fraction can be boxed as
/// one unit. Returns `None` if `bar` isn't a fraction bar.
///
/// A fraction bar is long and near-horizontal, with content adjacent above and
/// below that it overlaps and spans. The adjacency requirement keeps a far next
/// line from being treated as a denominator.
pub fn fraction_members(
    bar: &Stroke,
    others: &[&Stroke],
    cfg: &FractionConfig,
) -> Option<Vec<NodeId>> {
    let bb = bar.bounds()?;
    let w = bb.width();
    let h = bb.height();
    if w <= f32::EPSILON || h > cfg.max_height_ratio * w {
        return None;
    }
    // Endpoint slope check.
    let (first, last) = match bar.points.as_slice() {
        [first, .., last] => (first.pos, last.pos),
        _ => return None,
    };
    let dx = (last.x - first.x).abs();
    let dy = (last.y - first.y).abs();
    if dx <= f32::EPSILON || dy / dx > cfg.max_slope {
        return None;
    }

    let mut num_ids = Vec::new();
    let mut den_ids = Vec::new();
    let (mut num_lo, mut num_hi) = (f32::INFINITY, f32::NEG_INFINITY);
    let (mut den_lo, mut den_hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for s in others {
        if s.id == bar.id {
            continue;
        }
        let Some(sb) = s.bounds() else {
            continue;
        };
        let overlap = (sb.max.x.min(bb.max.x) - sb.min.x.max(bb.min.x)).max(0.0);
        let min_w = w.min(sb.width()).max(1.0);
        if overlap < cfg.min_x_overlap_ratio * min_w {
            continue;
        }
        let sh = sb.height().max(1.0);
        // Numerator: entirely above the bar and close to it.
        if sb.max.y <= bb.min.y && (bb.min.y - sb.max.y) <= cfg.max_adjacent_gap * sh {
            num_ids.push(s.id);
            num_lo = num_lo.min(sb.min.x);
            num_hi = num_hi.max(sb.max.x);
        }
        // Denominator: entirely below the bar and close to it.
        else if sb.min.y >= bb.max.y && (sb.min.y - bb.max.y) <= cfg.max_adjacent_gap * sh {
            den_ids.push(s.id);
            den_lo = den_lo.min(sb.min.x);
            den_hi = den_hi.max(sb.max.x);
        }
    }

    if num_ids.is_empty() || den_ids.is_empty() {
        return None; // need adjacent content on both sides
    }
    let num_w = (num_hi - num_lo).max(1.0);
    let den_w = (den_hi - den_lo).max(1.0);
    // The bar must actually span the numerator and the denominator.
    if w < cfg.min_span_ratio * num_w || w < cfg.min_span_ratio * den_w {
        return None;
    }

    let mut members = Vec::with_capacity(1 + num_ids.len() + den_ids.len());
    members.push(bar.id);
    members.extend(num_ids);
    members.extend(den_ids);
    Some(members)
}

#[cfg(test)]
mod tests {
    use super::*;
    use whiteboard_core::color::Color;
    use whiteboard_core::geometry::Vec2;
    use whiteboard_core::ids::NodeId;
    use whiteboard_core::stroke::StrokePoint;

    fn stroke(id: u64, pts: &[(f32, f32)]) -> Stroke {
        Stroke {
            id: NodeId(id),
            points: pts.iter().map(|&(x, y)| StrokePoint::new(Vec2::new(x, y))).collect(),
            width: 2.0,
            color: Color::BLACK,
        }
    }

    #[test]
    fn detects_a_fraction() {
        // Numerator just above, long bar, denominator just below — overlapping x.
        let num = stroke(1, &[(10.0, -15.0), (40.0, -5.0)]);
        let bar = stroke(2, &[(0.0, 0.0), (60.0, 0.0)]);
        let den = stroke(3, &[(10.0, 5.0), (40.0, 15.0)]);
        let others = [&num, &bar, &den];
        assert!(is_fraction_bar(&bar, &others, &FractionConfig::default()));
    }

    #[test]
    fn lone_bar_with_content_only_above_is_not_a_fraction() {
        let num = stroke(1, &[(10.0, -15.0), (40.0, -5.0)]);
        let bar = stroke(2, &[(0.0, 0.0), (60.0, 0.0)]);
        let others = [&num, &bar];
        assert!(!is_fraction_bar(&bar, &others, &FractionConfig::default()));
    }

    #[test]
    fn side_by_side_content_is_not_above_or_below() {
        // A minus sign: content to the sides, not overlapping above/below.
        let left = stroke(1, &[(-40.0, 0.0), (-20.0, 0.0)]);
        let bar = stroke(2, &[(0.0, 0.0), (60.0, 0.0)]);
        let right = stroke(3, &[(80.0, 0.0), (100.0, 0.0)]);
        let others = [&left, &bar, &right];
        assert!(!is_fraction_bar(&bar, &others, &FractionConfig::default()));
    }

    #[test]
    fn far_next_line_is_not_a_denominator() {
        // Numerator above; the only thing below is a full line far beneath.
        let num = stroke(1, &[(10.0, -15.0), (40.0, -5.0)]);
        let bar = stroke(2, &[(0.0, 0.0), (60.0, 0.0)]);
        // Next line well beyond the adjacency limit (height 10, gap 60 ≫ 4*10).
        let next = stroke(3, &[(0.0, 60.0), (60.0, 70.0)]);
        let others = [&num, &bar, &next];
        assert!(!is_fraction_bar(&bar, &others, &FractionConfig::default()));
    }

    #[test]
    fn short_crossbar_does_not_span_a_wide_line_below() {
        // A short flat stroke with a narrow bit above but a wide line below.
        let above = stroke(1, &[(0.0, -12.0), (8.0, -4.0)]);
        let bar = stroke(2, &[(0.0, 0.0), (12.0, 0.0)]); // short bar
        let wide_below = stroke(3, &[(0.0, 6.0), (90.0, 14.0)]);
        let others = [&above, &bar, &wide_below];
        assert!(!is_fraction_bar(&bar, &others, &FractionConfig::default()));
    }
}
