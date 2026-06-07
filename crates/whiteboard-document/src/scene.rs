//! The scene graph: a unified, ordered collection of heterogeneous nodes.
//!
//! Today the only node kind is a freehand [`Stroke`], but [`NodeContent`] is
//! deliberately an `#[non_exhaustive]` enum so that **images, PDF pages and
//! annotations** can be added later as additional variants — coexisting in the
//! same world-space scene graph — without changing the surrounding APIs or the
//! on-disk format's shape.

use serde::{Deserialize, Serialize};

use whiteboard_core::geometry::{point_in_polygon, Rect, Vec2};
use whiteboard_core::ids::{IdGenerator, NodeId};
use whiteboard_core::stroke::Stroke;

/// The payload of a scene node.
///
/// Planned future variants (not yet implemented):
/// * `Image(ImageNode)` — a raster image placed in world space.
/// * `PdfPage(PdfPageNode)` — a rendered/annotated PDF page.
/// * `Annotation(AnnotationNode)` — highlights, text notes, shapes.
///
/// New variants can be introduced without breaking match sites elsewhere thanks
/// to `#[non_exhaustive]`; the JSON tagging below keeps old documents readable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
#[non_exhaustive]
pub enum NodeContent {
    /// A vector freehand stroke.
    Stroke(Stroke),
}

/// A node in the scene graph: a stable id plus its content.
///
/// Z-order is implied by position in [`Scene`]'s node list (later = on top).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneNode {
    pub id: NodeId,
    pub content: NodeContent,
}

impl SceneNode {
    /// Wrap a stroke as a scene node. The node id mirrors the stroke id.
    pub fn from_stroke(stroke: Stroke) -> Self {
        Self {
            id: stroke.id,
            content: NodeContent::Stroke(stroke),
        }
    }

    /// World-space bounding box of this node, if it has spatial extent.
    pub fn bounds(&self) -> Option<Rect> {
        match &self.content {
            NodeContent::Stroke(s) => s.bounds(),
        }
    }
}

/// An ordered set of scene nodes plus the id allocator for the document.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Scene {
    nodes: Vec<SceneNode>,
    ids: IdGenerator,
}

impl Scene {
    /// Create an empty scene.
    pub fn new() -> Self {
        Self::default()
    }

    /// Allocate a fresh unique id for a node about to be created.
    pub fn allocate_id(&mut self) -> NodeId {
        self.ids.next_id()
    }

    /// All nodes, in z-order (back to front).
    pub fn nodes(&self) -> &[SceneNode] {
        &self.nodes
    }

    /// Number of nodes.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether the scene has no nodes.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Append a node on top of the others.
    pub fn push_node(&mut self, node: SceneNode) {
        self.nodes.push(node);
    }

    /// Remove and return the node with `id`, if present.
    pub fn remove_node(&mut self, id: NodeId) -> Option<SceneNode> {
        self.remove_node_indexed(id).map(|(_, node)| node)
    }

    /// Remove the node with `id`, returning its former index and value.
    ///
    /// The index allows callers (e.g. the eraser) to later restore the node at
    /// the same z-position.
    pub fn remove_node_indexed(&mut self, id: NodeId) -> Option<(usize, SceneNode)> {
        if let Some(index) = self.nodes.iter().position(|n| n.id == id) {
            Some((index, self.nodes.remove(index)))
        } else {
            None
        }
    }

    /// Insert a node at `index`, clamped to the current length.
    pub fn insert_node(&mut self, index: usize, node: SceneNode) {
        let index = index.min(self.nodes.len());
        self.nodes.insert(index, node);
    }

    /// Find the topmost node whose content is hit by `point` within `radius`
    /// (searched front-to-back so the visually topmost node wins).
    pub fn hit_topmost(&self, point: whiteboard_core::geometry::Vec2, radius: f32) -> Option<NodeId> {
        self.nodes.iter().rev().find_map(|node| match &node.content {
            NodeContent::Stroke(s) if s.hit_test(point, radius) => Some(node.id),
            _ => None,
        })
    }

    /// Ids of all nodes intersecting `rect`, in z-order. Used by the area eraser.
    pub fn nodes_in_rect(&self, rect: &Rect) -> Vec<NodeId> {
        self.nodes
            .iter()
            .filter_map(|node| match &node.content {
                NodeContent::Stroke(s) if s.intersects_rect(rect) => Some(node.id),
                _ => None,
            })
            .collect()
    }

    /// Ids of all nodes with any point inside the lasso `polygon` (world space).
    pub fn nodes_in_polygon(&self, polygon: &[Vec2]) -> Vec<NodeId> {
        self.nodes
            .iter()
            .filter_map(|node| match &node.content {
                NodeContent::Stroke(s)
                    if s.points.iter().any(|p| point_in_polygon(p.pos, polygon)) =>
                {
                    Some(node.id)
                }
                _ => None,
            })
            .collect()
    }

    /// Union of the world-space bounds of the given nodes, if any have extent.
    pub fn bounds_of(&self, ids: &[NodeId]) -> Option<Rect> {
        let mut acc: Option<Rect> = None;
        for node in &self.nodes {
            if ids.contains(&node.id) {
                if let Some(b) = node.bounds() {
                    acc = Some(match acc {
                        Some(a) => Rect {
                            min: a.min.min(b.min),
                            max: a.max.max(b.max),
                        },
                        None => b,
                    });
                }
            }
        }
        acc
    }

    /// Apply an affine `p' = p * scale + offset` to the given nodes' geometry,
    /// scaling pen width along with it. Used to move/scale a selection.
    pub fn apply_affine(&mut self, ids: &[NodeId], scale: f32, offset: Vec2) {
        for node in &mut self.nodes {
            if ids.contains(&node.id) {
                #[allow(irrefutable_let_patterns)]
                if let NodeContent::Stroke(s) = &mut node.content {
                    for p in &mut s.points {
                        p.pos = p.pos * scale + offset;
                    }
                    s.width *= scale.abs();
                }
            }
        }
    }

    /// Remove and return *all* nodes, leaving the scene empty.
    pub fn take_all(&mut self) -> Vec<SceneNode> {
        std::mem::take(&mut self.nodes)
    }

    /// Replace the node list wholesale (used by undo of a clear).
    pub fn set_nodes(&mut self, nodes: Vec<SceneNode>) {
        self.nodes = nodes;
    }

    /// Mutable access to a stroke by id, if present. Used to rewrite a stroke's
    /// geometry in place (e.g. straightening a recognized equals sign) while
    /// keeping its id and z-order — so index-based bookkeeping stays valid.
    pub fn stroke_mut(&mut self, id: NodeId) -> Option<&mut Stroke> {
        for node in &mut self.nodes {
            if node.id == id {
                #[allow(irrefutable_let_patterns)]
                if let NodeContent::Stroke(s) = &mut node.content {
                    return Some(s);
                }
            }
        }
        None
    }

    /// Iterate over the raw stroke data in the scene.
    ///
    /// This is the access point future ML/recognition engines use to read
    /// vector strokes directly from the document.
    pub fn strokes(&self) -> impl Iterator<Item = &Stroke> {
        self.nodes.iter().filter_map(|n| match &n.content {
            NodeContent::Stroke(s) => Some(s),
            #[allow(unreachable_patterns)]
            _ => None,
        })
    }
}
