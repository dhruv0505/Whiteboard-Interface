//! Line-break detection from stroke Y positions.
//!
//! As strokes are committed, callers maintain a running Y range for the current
//! line of writing. A new line is signalled when an incoming stroke's top edge
//! lands well below the current line's bottom edge — specifically, by more than
//! `gap_factor × current_line_height` (with an absolute floor of `min_gap`).

use whiteboard_core::stroke::Stroke;

/// Tunable thresholds for line-break detection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineConfig {
    /// Fraction of the current line's height that must separate the bottom of
    /// the current line from the top of the next stroke for it to count as a
    /// new line. `0.5` means the gap must be ≥ 50 % of the letter height.
    pub gap_factor: f32,
    /// Absolute minimum gap in world units — guards against false positives
    /// when only a tiny stroke has been drawn and `line_height` is near zero.
    pub min_gap: f32,
}

impl Default for LineConfig {
    fn default() -> Self {
        Self {
            gap_factor: 0.25,
            min_gap: 8.0,
        }
    }
}

/// Returns `true` if `stroke` begins a new line below the band
/// `line_y_min`..`line_y_max` (world-space Y, increasing downward).
///
/// The stroke must be non-empty (has a bounding box). A stroke whose top edge
/// is within the current line's Y band, or only a little below it, is
/// considered part of the same line.
pub fn is_new_line(
    stroke: &Stroke,
    line_y_min: f32,
    line_y_max: f32,
    cfg: &LineConfig,
) -> bool {
    let Some(b) = stroke.bounds() else {
        return false;
    };
    let line_height = (line_y_max - line_y_min).max(1.0);
    let threshold = (cfg.gap_factor * line_height).max(cfg.min_gap);
    // New line if the stroke's top is below the current line's bottom by enough.
    b.min.y >= line_y_max + threshold
}

#[cfg(test)]
mod tests {
    use super::*;
    use whiteboard_core::color::Color;
    use whiteboard_core::geometry::Vec2;
    use whiteboard_core::ids::NodeId;
    use whiteboard_core::stroke::StrokePoint;

    fn hline(id: u64, y: f32) -> Stroke {
        Stroke {
            id: NodeId(id),
            points: vec![
                StrokePoint::new(Vec2::new(0.0, y)),
                StrokePoint::new(Vec2::new(100.0, y)),
            ],
            width: 2.0,
            color: Color::BLACK,
        }
    }

    #[test]
    fn stroke_within_line_band_is_not_new_line() {
        // Line occupies y 0..20; new stroke at y=15 is still inside.
        let s = hline(1, 15.0);
        assert!(!is_new_line(&s, 0.0, 20.0, &LineConfig::default()));
    }

    #[test]
    fn stroke_just_below_is_not_new_line() {
        // Line y 0..20, height=20; threshold = max(0.25*20, 8) = max(5, 8) = 8.
        // Stroke at y=27 → gap from line bottom (padded) ≈ 26-20=6 < 8 → same line.
        let s = hline(1, 27.0);
        assert!(!is_new_line(&s, 0.0, 20.0, &LineConfig::default()));
    }

    #[test]
    fn stroke_well_below_is_new_line() {
        // Threshold = 8; stroke at y=30 → padded min ≈ 29, gap = 29-20=9 >= 8 → new line.
        let s = hline(1, 30.0);
        assert!(is_new_line(&s, 0.0, 20.0, &LineConfig::default()));
    }

    #[test]
    fn min_gap_applies_when_line_height_is_tiny() {
        // Line y 0..1, height=1; gap_factor*1=0.25 < min_gap=8.
        // Stroke at y=7 → padded min ≈ 6, gap=6-1=5 < 8 → same line.
        let close = hline(1, 7.0);
        assert!(!is_new_line(&close, 0.0, 1.0, &LineConfig::default()));
        // Stroke at y=10 → padded min ≈ 9, gap=9-1=8 >= 8 → new line.
        let far = hline(2, 10.0);
        assert!(is_new_line(&far, 0.0, 1.0, &LineConfig::default()));
    }
}
