//! Spatial clustering of strokes via union-find (DSU).
//!
//! While a bounding box is being *tracked* (accumulated but not yet generated),
//! strokes that are spatially close belong to the same cluster. A stroke drawn
//! far from the current cluster forms its own set — effectively dropping out of
//! the tracked box — but it stays in the DSU, so a later *bridging* stroke that
//! is close to both can union the sets and bring it back.

use std::collections::HashMap;

use whiteboard_core::geometry::Rect;
use whiteboard_core::ids::NodeId;
use whiteboard_core::stroke::Stroke;

/// Union-find over stroke ids. Unknown ids behave as their own singleton set.
#[derive(Default, Debug)]
pub struct StrokeClusters {
    parent: HashMap<NodeId, NodeId>,
    rank: HashMap<NodeId, u32>,
}

impl StrokeClusters {
    /// An empty DSU.
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget all clustering (e.g. on document clear/load).
    pub fn clear(&mut self) {
        self.parent.clear();
        self.rank.clear();
    }

    /// Ensure `id` exists as a singleton set.
    pub fn add(&mut self, id: NodeId) {
        self.parent.entry(id).or_insert(id);
        self.rank.entry(id).or_insert(0);
    }

    /// Representative of `id`'s set, with path compression. Unknown ids are
    /// treated as their own root.
    pub fn find(&mut self, id: NodeId) -> NodeId {
        let mut root = id;
        while let Some(&p) = self.parent.get(&root) {
            if p == root {
                break;
            }
            root = p;
        }
        // Compress the path so repeated lookups are cheap.
        let mut cur = id;
        while let Some(&p) = self.parent.get(&cur) {
            if p == root {
                break;
            }
            self.parent.insert(cur, root);
            cur = p;
        }
        root
    }

    /// Merge the sets containing `a` and `b`.
    pub fn union(&mut self, a: NodeId, b: NodeId) {
        self.add(a);
        self.add(b);
        let (ra, rb) = (self.find(a), self.find(b));
        if ra == rb {
            return;
        }
        let (rka, rkb) = (self.rank[&ra], self.rank[&rb]);
        if rka < rkb {
            self.parent.insert(ra, rb);
        } else if rka > rkb {
            self.parent.insert(rb, ra);
        } else {
            self.parent.insert(rb, ra);
            *self.rank.get_mut(&ra).unwrap() += 1;
        }
    }

    /// Whether `a` and `b` are in the same set.
    pub fn connected(&mut self, a: NodeId, b: NodeId) -> bool {
        self.find(a) == self.find(b)
    }
}

/// True if two strokes are close enough to share a cluster: the gap between
/// their bounding boxes is within `factor` times the taller box's height. This
/// keeps normal intra-line spacing connected while separating genuinely distant
/// strokes.
pub fn strokes_close(a: &Stroke, b: &Stroke, factor: f32) -> bool {
    match (a.bounds(), b.bounds()) {
        (Some(ba), Some(bb)) => rects_close(ba, bb, factor),
        _ => false,
    }
}

/// Gap-based proximity test between two rectangles (0 gap if they overlap).
fn rects_close(a: Rect, b: Rect, factor: f32) -> bool {
    let dx = (a.min.x - b.max.x).max(b.min.x - a.max.x).max(0.0);
    let dy = (a.min.y - b.max.y).max(b.min.y - a.max.y).max(0.0);
    let gap = (dx * dx + dy * dy).sqrt();
    let scale = a.height().max(b.height()).max(1.0);
    gap <= factor * scale
}

#[cfg(test)]
mod tests {
    use super::*;
    use whiteboard_core::color::Color;
    use whiteboard_core::geometry::Vec2;
    use whiteboard_core::stroke::StrokePoint;

    fn hstroke(id: u64, x0: f32, x1: f32, y: f32) -> Stroke {
        Stroke {
            id: NodeId(id),
            points: vec![
                StrokePoint::new(Vec2::new(x0, y)),
                StrokePoint::new(Vec2::new(x1, y + 20.0)),
            ],
            width: 2.0,
            color: Color::BLACK,
        }
    }

    #[test]
    fn close_strokes_connect_far_ones_do_not() {
        // Two letters a small gap apart (height ~20, gap ~5).
        let a = hstroke(1, 0.0, 10.0, 0.0);
        let b = hstroke(2, 15.0, 25.0, 0.0);
        // A third far away (gap ~200 ≫ 2.5 * 20).
        let c = hstroke(3, 230.0, 240.0, 0.0);
        assert!(strokes_close(&a, &b, 2.5));
        assert!(!strokes_close(&b, &c, 2.5));
    }

    #[test]
    fn dsu_unions_and_reconnects() {
        let mut dsu = StrokeClusters::new();
        dsu.union(NodeId(1), NodeId(2)); // a–b
        assert!(dsu.connected(NodeId(1), NodeId(2)));
        assert!(!dsu.connected(NodeId(1), NodeId(3)));
        // A bridging stroke connects 3 to the existing set.
        dsu.union(NodeId(2), NodeId(3));
        assert!(dsu.connected(NodeId(1), NodeId(3)));
    }
}
