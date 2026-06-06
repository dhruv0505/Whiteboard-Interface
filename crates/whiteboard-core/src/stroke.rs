//! Vector stroke data.
//!
//! Per the project's "vector-based everything" principle, freehand input is
//! stored as a sequence of sampled points in **world coordinates**, never as
//! rasterized pixels. Each sample carries a `pressure` value so stylus/tablet
//! input can be represented losslessly later; mouse input simply reports `1.0`.

use serde::{Deserialize, Serialize};

use crate::color::Color;
use crate::geometry::{Rect, Vec2};
use crate::ids::StrokeId;

/// A single sampled point along a stroke.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct StrokePoint {
    /// Position in world space.
    pub pos: Vec2,
    /// Normalized pen pressure in `0.0..=1.0` (`1.0` for devices without it).
    pub pressure: f32,
}

impl StrokePoint {
    /// A point with full pressure (suitable for mouse input).
    #[inline]
    pub fn new(pos: Vec2) -> Self {
        Self { pos, pressure: 1.0 }
    }

    /// A point with an explicit pressure value.
    #[inline]
    pub fn with_pressure(pos: Vec2, pressure: f32) -> Self {
        Self {
            pos,
            pressure: pressure.clamp(0.0, 1.0),
        }
    }
}

/// A freehand stroke: an ordered polyline of pressure-aware samples.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stroke {
    /// Stable identifier (matches the owning scene node's id).
    pub id: StrokeId,
    /// Sampled points, in world space, in capture order.
    pub points: Vec<StrokePoint>,
    /// Nominal pen width in world units.
    pub width: f32,
    /// Stroke color.
    pub color: Color,
}

impl Stroke {
    /// Create an empty stroke with the given id and pen style.
    pub fn new(id: StrokeId, width: f32, color: Color) -> Self {
        Self {
            id,
            points: Vec::new(),
            width,
            color,
        }
    }

    /// Append a sample.
    #[inline]
    pub fn push(&mut self, point: StrokePoint) {
        self.points.push(point);
    }

    /// True if the stroke has no samples.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// Axis-aligned bounding box of the stroke's points, padded by half the pen
    /// width. Returns `None` for an empty stroke. Used for viewport culling.
    pub fn bounds(&self) -> Option<Rect> {
        let mut iter = self.points.iter();
        let first = iter.next()?.pos;
        let mut min = first;
        let mut max = first;
        for p in iter {
            min = min.min(p.pos);
            max = max.max(p.pos);
        }
        Some(Rect { min, max }.expanded(self.width * 0.5))
    }

    /// True if `point` lies within `radius` of the stroke's outline.
    ///
    /// The pen's half-width is added to `radius`, so thick strokes are easier to
    /// hit. Used for eraser hit-testing.
    pub fn hit_test(&self, point: Vec2, radius: f32) -> bool {
        let threshold = radius + self.width * 0.5;
        match self.points.as_slice() {
            [] => false,
            // A single sample is a dot.
            [only] => point.distance(only.pos) <= threshold,
            samples => samples
                .windows(2)
                .any(|w| point.distance_to_segment(w[0].pos, w[1].pos) <= threshold),
        }
    }

    /// True if any part of the stroke lies within `rect`. Used by the area
    /// (marquee) eraser.
    pub fn intersects_rect(&self, rect: &Rect) -> bool {
        match self.points.as_slice() {
            [] => false,
            [only] => rect.contains(only.pos),
            samples => samples
                .windows(2)
                .any(|w| rect.intersects_segment(w[0].pos, w[1].pos)),
        }
    }

    /// Erase the portion of this stroke swept by an eraser of `radius` moved
    /// along `path` (a polyline of world-space centers), keeping the rest.
    ///
    /// Returns:
    /// * `None` if the eraser never touches the stroke (leave it untouched), or
    /// * `Some(runs)` otherwise, where each run is the points of a surviving
    ///   fragment. An empty `Vec` means the stroke was erased entirely.
    ///
    /// The stroke is resampled finely and points within `radius` of the eraser
    /// path are dropped; cuts are refined to land near the eraser's edge so the
    /// surviving fragments meet it cleanly.
    pub fn split_by_eraser(&self, path: &[Vec2], radius: f32) -> Option<Vec<Vec<StrokePoint>>> {
        if path.is_empty() {
            return None;
        }
        let radius = radius.max(0.0);
        let covered = |p: Vec2| -> bool {
            if path.len() == 1 {
                p.distance(path[0]) <= radius
            } else {
                path.windows(2)
                    .any(|w| p.distance_to_segment(w[0], w[1]) <= radius)
            }
        };

        // Dots are all-or-nothing.
        match self.points.as_slice() {
            [] => return None,
            [only] => {
                return if covered(only.pos) { Some(Vec::new()) } else { None };
            }
            _ => {}
        }

        // Resample along arc length (including original vertices) so the cut
        // resolution is independent of the original point spacing.
        let total: f32 = self
            .points
            .windows(2)
            .map(|w| w[0].pos.distance(w[1].pos))
            .sum();
        // Fine enough for clean cuts, but bounded so huge strokes stay cheap.
        let step = (radius * 0.25).max(0.5).max(total / 20_000.0);

        let mut samples: Vec<StrokePoint> = Vec::with_capacity(self.points.len());
        samples.push(self.points[0]);
        for w in self.points.windows(2) {
            let (a, b) = (w[0], w[1]);
            let seg_len = a.pos.distance(b.pos);
            if seg_len <= f32::EPSILON {
                continue;
            }
            let n = (seg_len / step).ceil().max(1.0) as usize;
            for k in 1..=n {
                let t = k as f32 / n as f32;
                samples.push(lerp_point(a, b, t));
            }
        }

        let flags: Vec<bool> = samples.iter().map(|s| covered(s.pos)).collect();
        if !flags.iter().any(|&c| c) {
            return None; // never touched
        }

        // Walk the samples, emitting runs of uncovered points. At each
        // coverage transition, insert a refined boundary point.
        let refine = |a: StrokePoint, b: StrokePoint| -> StrokePoint {
            let a_cov = covered(a.pos);
            let (mut lo, mut hi) = (0.0f32, 1.0f32);
            for _ in 0..8 {
                let mid = 0.5 * (lo + hi);
                let pos = a.pos + (b.pos - a.pos) * mid;
                if covered(pos) == a_cov {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            lerp_point(a, b, 0.5 * (lo + hi))
        };

        let mut runs: Vec<Vec<StrokePoint>> = Vec::new();
        let mut current: Vec<StrokePoint> = Vec::new();
        if !flags[0] {
            current.push(samples[0]);
        }
        for i in 1..samples.len() {
            match (flags[i - 1], flags[i]) {
                // entering the eraser: close the surviving run at the edge.
                (false, true) => {
                    current.push(refine(samples[i - 1], samples[i]));
                    if current.len() >= 2 {
                        runs.push(std::mem::take(&mut current));
                    } else {
                        current.clear();
                    }
                }
                // leaving the eraser: start a new run at the edge.
                (true, false) => {
                    current.clear();
                    current.push(refine(samples[i - 1], samples[i]));
                    current.push(samples[i]);
                }
                // staying outside: extend the run.
                (false, false) => current.push(samples[i]),
                // staying inside: nothing survives.
                (true, true) => {}
            }
        }
        if current.len() >= 2 {
            runs.push(current);
        }

        Some(runs)
    }
}

/// Linear interpolation of position and pressure between two samples.
#[inline]
fn lerp_point(a: StrokePoint, b: StrokePoint, t: f32) -> StrokePoint {
    StrokePoint {
        pos: a.pos + (b.pos - a.pos) * t,
        pressure: a.pressure + (b.pressure - a.pressure) * t,
    }
}

/// The active pen style applied to newly created strokes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct StrokeStyle {
    /// Pen width in world units.
    pub width: f32,
    /// Pen color.
    pub color: Color,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self {
            width: 3.0,
            color: Color::BLACK,
        }
    }
}
