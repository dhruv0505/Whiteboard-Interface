//! Concrete, reversible document operations.
//!
//! These implement the generic [`Command`](whiteboard_core::Command) trait over
//! [`Document`]. Each variant carries exactly the data needed to undo itself,
//! and is written to avoid cloning scene data: nodes are *moved* between the
//! command and the scene as the operation is applied and reverted.

use whiteboard_core::geometry::Vec2;
use whiteboard_core::ids::NodeId;
use whiteboard_core::Command;

use crate::document::Document;
use crate::scene::SceneNode;

/// A node together with the z-index it occupied, so it can be restored in place.
#[derive(Debug, Clone)]
pub struct RemovedNode {
    pub index: usize,
    pub node: SceneNode,
}

/// An undoable change to a [`Document`].
#[derive(Debug)]
pub enum DocumentCommand {
    /// Add a single node to the scene.
    ///
    /// While the node is live in the scene, `node` is `None`; while undone it
    /// holds the node again, so apply/undo ping-pong ownership without cloning.
    AddNode {
        id: NodeId,
        node: Option<SceneNode>,
    },
    /// Remove a set of nodes (the eraser's per-gesture result).
    ///
    /// Each entry records the node and its former index; undo re-inserts them at
    /// those positions (in reverse order) to preserve z-order.
    RemoveNodes { removed: Vec<RemovedNode> },
    /// Replace a set of nodes with another set (the partial eraser: original
    /// strokes swapped for their surviving fragments). Applying removes
    /// `removed` and inserts `added`; undo does the reverse.
    Replace {
        removed: Vec<RemovedNode>,
        added: Vec<RemovedNode>,
    },
    /// Apply an affine transform `p' = p * scale + offset` to a set of nodes
    /// (moving/scaling a lasso selection). Undo applies the inverse.
    AffineNodes {
        ids: Vec<NodeId>,
        scale: f32,
        offset: Vec2,
    },
    /// Remove every node from the scene (the "Clear canvas" action).
    ///
    /// `removed` holds the cleared nodes only while the command is in the undone
    /// state.
    Clear { removed: Vec<SceneNode> },
}

impl DocumentCommand {
    /// Build an "add node" command for `node`.
    pub fn add(node: SceneNode) -> Self {
        DocumentCommand::AddNode {
            id: node.id,
            node: Some(node),
        }
    }

    /// Build a "clear canvas" command.
    pub fn clear() -> Self {
        DocumentCommand::Clear {
            removed: Vec::new(),
        }
    }

    /// Build a "remove nodes" command from already-removed nodes. Pair this with
    /// [`History::push_executed`](whiteboard_core::History::push_executed): the
    /// nodes have already been taken out of the scene, so it must not re-apply.
    pub fn remove_nodes(removed: Vec<RemovedNode>) -> Self {
        DocumentCommand::RemoveNodes { removed }
    }

    /// Build a "replace nodes" command. The `removed` nodes must still be in the
    /// scene; use it with [`History::execute`](whiteboard_core::History::execute).
    pub fn replace(removed: Vec<RemovedNode>, added: Vec<RemovedNode>) -> Self {
        DocumentCommand::Replace { removed, added }
    }

    /// Build an affine-transform command (move/scale of a selection). The
    /// transform is assumed already applied live; pair with
    /// [`History::push_executed`](whiteboard_core::History::push_executed).
    pub fn affine(ids: Vec<NodeId>, scale: f32, offset: Vec2) -> Self {
        DocumentCommand::AffineNodes { ids, scale, offset }
    }
}

impl Command for DocumentCommand {
    type State = Document;

    fn apply(&mut self, doc: &mut Document) {
        match self {
            DocumentCommand::AddNode { node, .. } => {
                if let Some(node) = node.take() {
                    doc.scene.push_node(node);
                }
            }
            DocumentCommand::RemoveNodes { removed } => {
                // Re-remove on redo, refreshing each node's current index so the
                // next undo restores it correctly.
                for entry in removed.iter_mut() {
                    if let Some((index, _)) = doc.scene.remove_node_indexed(entry.node.id) {
                        entry.index = index;
                    }
                }
            }
            DocumentCommand::Replace { removed, added } => {
                // Remove originals (refreshing their indices for undo), then
                // insert the replacements at the originals' positions.
                for entry in removed.iter_mut() {
                    if let Some((index, _)) = doc.scene.remove_node_indexed(entry.node.id) {
                        entry.index = index;
                    }
                }
                let mut adds: Vec<&RemovedNode> = added.iter().collect();
                adds.sort_by_key(|e| e.index);
                for entry in adds {
                    doc.scene.insert_node(entry.index, entry.node.clone());
                }
            }
            DocumentCommand::AffineNodes { ids, scale, offset } => {
                doc.scene.apply_affine(ids, *scale, *offset);
            }
            DocumentCommand::Clear { removed } => {
                // Move the live nodes out of the scene and hold them for undo.
                *removed = doc.scene.take_all();
            }
        }
    }

    fn undo(&mut self, doc: &mut Document) {
        match self {
            DocumentCommand::AddNode { id, node } => {
                *node = doc.scene.remove_node(*id);
            }
            DocumentCommand::RemoveNodes { removed } => {
                // Restore in reverse index order so earlier insertions don't
                // shift the positions of later ones.
                for entry in removed.iter().rev() {
                    doc.scene.insert_node(entry.index, entry.node.clone());
                }
            }
            DocumentCommand::Replace { removed, added } => {
                // Remove the replacements, then restore the originals in place.
                for entry in added.iter() {
                    doc.scene.remove_node(entry.node.id);
                }
                for entry in removed.iter().rev() {
                    doc.scene.insert_node(entry.index, entry.node.clone());
                }
            }
            DocumentCommand::AffineNodes { ids, scale, offset } => {
                // Inverse of p' = p*scale + offset is p = (p' - offset)/scale.
                let inv = 1.0 / *scale;
                doc.scene.apply_affine(ids, inv, -*offset * inv);
            }
            DocumentCommand::Clear { removed } => {
                doc.scene.set_nodes(std::mem::take(removed));
            }
        }
    }
}
