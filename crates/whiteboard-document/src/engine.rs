//! The [`Engine`]: the GUI-independent heart of the application.
//!
//! It owns the document, the camera, the undo/redo history and the active-tool
//! state, and exposes a small command surface plus a single
//! [`handle_input`](Engine::handle_input) entry point. Frontends translate
//! platform events into [`InputEvent`]s, forward them here, and render the
//! resulting state — keeping all interaction logic out of the UI layer.

use whiteboard_core::camera::Camera;
use whiteboard_core::color::Color;
use whiteboard_core::geometry::{Rect, Vec2, Viewport};
use whiteboard_core::history::History;
use whiteboard_core::ids::NodeId;
use whiteboard_core::input::{InputEvent, PointerButton, PointerEvent, PointerPhase};
use whiteboard_core::stroke::{Stroke, StrokePoint, StrokeStyle};
use whiteboard_core::tool::Tool;
use std::collections::HashSet;

use whiteboard_ml::{
    detect_equals_pair, edit_begins_append, edit_continues, is_new_line, strokes_close, ContentBox,
    EditConfig, EqualsConfig, FractionConfig, LineConfig, StrokeClusters,
};

use crate::command::{DocumentCommand, RemovedNode};
use crate::document::Document;
use crate::persistence::{self, PersistError};
use crate::scene::{NodeContent, SceneNode};

/// Minimum cursor travel (in screen pixels) between captured stroke samples.
/// Throttles point density so fast strokes stay light without visible faceting.
const MIN_SAMPLE_DISTANCE_PX: f32 = 1.5;

/// Scroll-to-zoom sensitivity. `factor = exp(delta * SENSITIVITY)` gives smooth,
/// multiplicative (zoom-consistent) steps.
const ZOOM_SENSITIVITY: f32 = 0.02;

/// Pan responsiveness multiplier applied to drag deltas (higher = less
/// resistance).
const PAN_SENSITIVITY: f32 = 2.0;

/// Default eraser hit radius in **screen pixels**; converted to world units per
/// zoom so the eraser feels the same size at every zoom level. Used as the
/// starting value for the engine's adjustable [`Engine::eraser_radius`].
pub const ERASER_SCREEN_RADIUS: f32 = 12.0;

/// Bounds (screen pixels) the adjustable eraser radius is clamped to.
pub const ERASER_RADIUS_RANGE: std::ops::RangeInclusive<f32> = 2.0..=40.0;

/// Side length, in **screen pixels**, of a selection's corner resize handle.
pub const HANDLE_SCREEN_SIZE: f32 = 10.0;

/// A content box queued for handwriting recognition (e.g. via Mathpix).
///
/// Produced whenever the engine finalizes a content box. The frontend drains
/// these with [`Engine::take_pending_recognitions`], runs recognition off the
/// hot path, and feeds the result back via [`Engine::apply_recognition`].
#[derive(Clone, Debug)]
pub struct RecognitionJob {
    /// World-space box around the strokes.
    pub bounds: Rect,
    /// A snapshot (clones) of the strokes inside the box, in draw order.
    pub strokes: Vec<Stroke>,
}

impl RecognitionJob {
    /// The ids of the strokes captured by this job.
    pub fn stroke_ids(&self) -> Vec<NodeId> {
        self.strokes.iter().map(|s| s.id).collect()
    }
}

/// Cluster connection distance as a multiple of stroke height: two strokes join
/// the same cluster when the gap between their bounding boxes is within this
/// many stroke-heights. Kept fairly tight so a stroke drawn even a little way
/// off forms its own cluster.
const CLUSTER_CONNECT_FACTOR: f32 = 1.2;

/// The most recently boxed line, kept under watch until the next line break.
///
/// A line break boxes (and converts) the completed line *immediately*. We keep
/// this record so that, if a horizontal divider is later drawn in the gap
/// between this line and the new one, the conversion can be reverted — the box
/// removed and the original handwriting restored.
#[derive(Clone, Debug)]
struct WatchedLineBox {
    bounds: Rect,
    /// The original strokes of the line, for restoring on revert.
    strokes: Vec<Stroke>,
    /// Vertical gap (world Y) to watch: completed line's bottom..new line's top.
    gap_lo: f32,
    gap_hi: f32,
}

/// A recognized expression: the box it occupied, the LaTeX it became, and a
/// rendered SVG of the typeset math (empty if rendering was unavailable).
#[derive(Clone, Debug)]
pub struct RecognizedExpr {
    /// World-space box the original strokes occupied.
    pub bounds: Rect,
    /// Recognized LaTeX (math delimiters stripped). Doubles as the cache key for
    /// the frontend's rendered-math cache, so a changed source invalidates it.
    pub latex: String,
    /// Rendered SVG of the math (resolution-independent); empty if none.
    pub svg: String,
    /// Snapshot of the original handwriting strokes this expression was
    /// recognized from. Retained so the expression can later be **edited**:
    /// drawing over or next to its box restores these strokes and re-recognizes
    /// them together with the new ones (see [`Engine::handle_edit_session`]).
    pub strokes: Vec<Stroke>,
}

/// An in-progress edit of an already-recognized expression.
///
/// Entered when a freshly drawn stroke intersects (or sits very close to) a
/// [`RecognizedExpr`]'s box. The expression's typeset rendering is removed, its
/// original handwriting restored to the scene, and strokes accumulate into
/// `member_ids` until a stroke fails the continue test — at which point the set
/// is sent back to recognition. `bounds` grows as strokes join, so each new
/// stroke is tested against the *current* extent.
#[derive(Clone, Debug)]
struct EditSession {
    /// The previous recognition result, kept so a low-confidence re-recognition
    /// can revert to it.
    old: RecognizedExpr,
    /// All strokes currently in the edit set (restored originals + new strokes),
    /// by id. They live in the scene; order is taken from the scene at submit.
    member_ids: Vec<NodeId>,
    /// The subset of `member_ids` that came from `old` (restored handwriting).
    /// On a revert these are removed (the old typeset stands in for them) while
    /// the newly drawn strokes are kept.
    original_ids: Vec<NodeId>,
    /// Running union of the member strokes' bounds — the growing edit box.
    bounds: Rect,
}

/// An edit that has been submitted for re-recognition, awaiting its result.
///
/// Keyed by `submit_bounds` (the box handed to the recognizer) so the async
/// result can be routed to edit semantics: apply on success, revert on low
/// confidence. Mirrors how pending content boxes are matched by bounds.
#[derive(Clone, Debug)]
struct PendingEdit {
    submit_bounds: Rect,
    old: RecognizedExpr,
    member_ids: Vec<NodeId>,
    original_ids: Vec<NodeId>,
}

/// The current pointer-driven interaction.
enum Interaction {
    /// Nothing in progress.
    Idle,
    /// Drawing a stroke; holds the in-progress stroke in world coordinates.
    Drawing(Stroke),
    /// Erasing whole strokes; accumulates removed nodes for one undoable gesture.
    Erasing { removed: Vec<RemovedNode> },
    /// Partial erasing; collects the eraser path (world centers) and radius, and
    /// applies the cut on release.
    PartialErasing { path: Vec<Vec2>, radius: f32 },
    /// Drawing a lasso; collects the selection polygon in world space.
    LassoDrawing { path: Vec<Vec2> },
    /// Moving the current selection; tracks last world pos and net translation.
    MovingSelection { last: Vec2, net_offset: Vec2 },
    /// Scaling the current selection about a fixed pivot (the opposite corner).
    ScalingSelection {
        pivot: Vec2,
        start_dist: f32,
        applied: f32,
    },
    /// Panning the camera; holds the last screen-space pointer position.
    Panning { last: Vec2 },
}

/// The application engine.
pub struct Engine {
    document: Document,
    history: History<DocumentCommand>,
    camera: Camera,
    viewport: Viewport,
    style: StrokeStyle,
    /// Eraser hit radius in **screen pixels**, adjustable from the toolbar. Kept
    /// separate from the pen's [`StrokeStyle::width`] so each tool remembers its
    /// own size across tool switches.
    eraser_radius: f32,
    tool: Tool,
    interaction: Interaction,
    /// Ids of the currently lasso-selected nodes (empty = no selection).
    selection: Vec<NodeId>,
    /// Last known pointer position in screen space, updated on every pointer
    /// event. Used by [`Engine::insert_equals_at_cursor`] to place the sign.
    cursor_screen: Vec2,
    /// One entry per detected equals sign, each boxing the strokes written
    /// *since the previous equals sign* (or session start). Grows as the user
    /// keeps writing expressions.
    content_boxes: Vec<ContentBox>,
    /// Index into the scene's stroke list where the current group begins — i.e.
    /// the stroke after the most recently detected equals sign's second bar.
    group_start: usize,
    /// Scene-stroke index where the current line starts.
    line_start: usize,
    /// After an equals sign fires, holds `(bar_x_min, bar_x_max, boxes_start,
    /// prev_group_start)`. If the very next stroke lands inside the bar x-range,
    /// the just-pushed content boxes are revoked and `group_start` is restored so
    /// those strokes re-enter the next group.
    pending_equals_x: Option<(f32, f32, usize, usize)>,
    /// Running Y extents (world-space min and max) of the current line of writing.
    current_line_y: Option<(f32, f32)>,
    /// Content boxes finalized but not yet picked up for recognition. Drained by
    /// the frontend each frame; kept 1:1 with the tail of `content_boxes` until
    /// drained.
    pending_recognitions: Vec<RecognitionJob>,
    /// Completed recognitions, drawn as LaTeX in place of the original strokes.
    recognized: Vec<RecognizedExpr>,
    /// The most recently boxed line, watched for a later divider (see
    /// [`WatchedLineBox`]). Replaced on each line break, cleared on revert.
    watched_line_box: Option<WatchedLineBox>,
    /// Spatial union-find over strokes. A far-away stroke forms its own cluster
    /// and drops out of the tracked box; a bridging stroke reconnects them.
    clusters: StrokeClusters,
    /// The active edit of a recognized expression, if any (see [`EditSession`]).
    /// While set, normal equals/line detection is suspended.
    edit_session: Option<EditSession>,
    /// Edits submitted for re-recognition, awaiting their async result. Matched
    /// by bounds, like `content_boxes`.
    pending_edits: Vec<PendingEdit>,
}

impl Engine {
    /// Create an engine with an empty document and default view/style.
    pub fn new() -> Self {
        Self {
            document: Document::new(),
            history: History::new(),
            camera: Camera::default(),
            viewport: Viewport::default(),
            style: StrokeStyle::default(),
            eraser_radius: ERASER_SCREEN_RADIUS,
            tool: Tool::default(),
            interaction: Interaction::Idle,
            selection: Vec::new(),
            cursor_screen: Vec2::ZERO,
            content_boxes: Vec::new(),
            group_start: 0,
            line_start: 0,
            pending_equals_x: None,
            current_line_y: None,
            pending_recognitions: Vec::new(),
            recognized: Vec::new(),
            watched_line_box: None,
            clusters: StrokeClusters::new(),
            edit_session: None,
            pending_edits: Vec::new(),
        }
    }

    // --- Frame setup -------------------------------------------------------

    /// Update the drawing-surface size for this frame. Frontends call this each
    /// frame before forwarding input or rendering.
    pub fn set_viewport(&mut self, viewport: Viewport) {
        self.viewport = viewport;
    }

    // --- Read access (for rendering) ---------------------------------------

    /// The document being edited.
    pub fn document(&self) -> &Document {
        &self.document
    }

    /// The current camera.
    pub fn camera(&self) -> &Camera {
        &self.camera
    }

    /// Mutable camera access (e.g. for a "reset view" button).
    pub fn camera_mut(&mut self) -> &mut Camera {
        &mut self.camera
    }

    /// The current viewport.
    pub fn viewport(&self) -> Viewport {
        self.viewport
    }

    /// The active pen style.
    pub fn style(&self) -> StrokeStyle {
        self.style
    }

    /// Mutable pen-style access (toolbar color/width controls).
    pub fn style_mut(&mut self) -> &mut StrokeStyle {
        &mut self.style
    }

    /// The active tool / mode.
    pub fn tool(&self) -> Tool {
        self.tool
    }

    /// Switch tools. Any in-progress interaction is finalized first so a
    /// half-finished stroke or erase gesture isn't lost or left dangling.
    pub fn set_tool(&mut self, tool: Tool) {
        if self.tool != tool {
            self.cancel_interaction();
            // A selection only makes sense while the lasso tool is active.
            if tool != Tool::Lasso {
                self.selection.clear();
            }
            self.tool = tool;
        }
    }

    /// Eraser hit radius in world units at the current zoom (for cursor preview).
    pub fn eraser_world_radius(&self) -> f32 {
        self.eraser_radius / self.camera.zoom
    }

    /// The adjustable eraser radius, in **screen pixels**.
    pub fn eraser_radius(&self) -> f32 {
        self.eraser_radius
    }

    /// Set the eraser radius (screen pixels), clamped to [`ERASER_RADIUS_RANGE`].
    pub fn set_eraser_radius(&mut self, radius: f32) {
        self.eraser_radius = radius.clamp(*ERASER_RADIUS_RANGE.start(), *ERASER_RADIUS_RANGE.end());
    }

    /// The in-progress partial-eraser path (world centers) and radius, if any.
    /// Frontends use it to preview the cut and draw the eraser cursor.
    pub fn partial_eraser(&self) -> Option<(&[Vec2], f32)> {
        match &self.interaction {
            Interaction::PartialErasing { path, radius } => Some((path.as_slice(), *radius)),
            _ => None,
        }
    }

    /// The stroke currently being drawn, if any, for live rendering.
    pub fn in_progress_stroke(&self) -> Option<&Stroke> {
        match &self.interaction {
            Interaction::Drawing(stroke) => Some(stroke),
            _ => None,
        }
    }

    /// Whether an undo step is available.
    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    /// Whether a redo step is available.
    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    // --- Input -------------------------------------------------------------

    /// Process one input event.
    pub fn handle_input(&mut self, event: InputEvent) {
        match event {
            InputEvent::Pointer(p) => self.handle_pointer(p),
            InputEvent::Scroll { delta, position } => {
                let factor = (delta * ZOOM_SENSITIVITY).exp();
                self.camera.zoom_around(position, factor, self.viewport);
            }
        }
    }

    fn handle_pointer(&mut self, p: PointerEvent) {
        self.cursor_screen = p.position;
        match (p.button, p.phase) {
            // The primary button's behavior depends on the active tool.
            (PointerButton::Primary, PointerPhase::Begin) => match self.tool {
                Tool::Pen => self.begin_stroke(p),
                Tool::Eraser => self.begin_erase(p),
                Tool::AreaEraser => self.begin_partial_erase(p.position),
                Tool::Lasso => self.begin_lasso(p.position),
                Tool::Hand => self.begin_pan(p.position),
            },
            (PointerButton::Primary, PointerPhase::Update) => match self.tool {
                Tool::Pen => self.extend_stroke(p),
                Tool::Eraser => self.erase_at(p.position),
                Tool::AreaEraser => self.update_partial_erase(p.position),
                Tool::Lasso => self.update_lasso(p.position),
                Tool::Hand => self.update_pan(p.position),
            },
            (PointerButton::Primary, PointerPhase::End) => self.finish_primary(),

            // The middle button always pans, regardless of tool.
            (PointerButton::Middle, PointerPhase::Begin) => self.begin_pan(p.position),
            (PointerButton::Middle, PointerPhase::Update) => self.update_pan(p.position),
            (PointerButton::Middle, PointerPhase::End) => self.end_pan(),

            _ => {}
        }
    }

    /// Finalize whatever the primary button was doing.
    fn finish_primary(&mut self) {
        match &self.interaction {
            Interaction::Drawing(_) => self.finish_stroke(),
            Interaction::Erasing { .. } => self.commit_erase(),
            Interaction::PartialErasing { .. } => self.commit_partial_erase(),
            Interaction::LassoDrawing { .. } => self.commit_lasso(),
            Interaction::MovingSelection { .. } => self.commit_move(),
            Interaction::ScalingSelection { .. } => self.commit_scale(),
            Interaction::Panning { .. } => self.end_pan(),
            Interaction::Idle => {}
        }
    }

    // --- Panning ----------------------------------------------------------

    fn begin_pan(&mut self, position: Vec2) {
        self.interaction = Interaction::Panning { last: position };
    }

    fn update_pan(&mut self, position: Vec2) {
        if let Interaction::Panning { last } = &mut self.interaction {
            let delta = position - *last;
            *last = position;
            self.camera.pan_by_screen(delta * PAN_SENSITIVITY);
        }
    }

    fn end_pan(&mut self) {
        if matches!(self.interaction, Interaction::Panning { .. }) {
            self.interaction = Interaction::Idle;
        }
    }

    // --- Erasing ----------------------------------------------------------

    fn begin_erase(&mut self, p: PointerEvent) {
        self.interaction = Interaction::Erasing { removed: Vec::new() };
        self.erase_at(p.position);
    }

    /// Remove the topmost stroke under the cursor, accumulating it for undo.
    fn erase_at(&mut self, position: Vec2) {
        if !matches!(self.interaction, Interaction::Erasing { .. }) {
            return;
        }
        let world = self.camera.screen_to_world(position, self.viewport);
        let radius = self.eraser_world_radius();
        // Erase every stroke currently under the cursor (handles overlaps and
        // fast drags that would otherwise skip strokes between samples).
        while let Some(id) = self.document.scene.hit_topmost(world, radius) {
            if let Some((index, node)) = self.document.scene.remove_node_indexed(id) {
                if let Interaction::Erasing { removed } = &mut self.interaction {
                    removed.push(RemovedNode { index, node });
                }
            } else {
                break;
            }
        }
    }

    /// Commit the current erase gesture as a single undoable command.
    fn commit_erase(&mut self) {
        if let Interaction::Erasing { removed } =
            std::mem::replace(&mut self.interaction, Interaction::Idle)
        {
            if !removed.is_empty() {
                // The nodes are already out of the scene, so push without
                // re-applying.
                self.history
                    .push_executed(DocumentCommand::remove_nodes(removed));
            }
        }
    }

    // --- Partial erasing --------------------------------------------------

    fn begin_partial_erase(&mut self, position: Vec2) {
        let world = self.camera.screen_to_world(position, self.viewport);
        let radius = self.eraser_world_radius();
        self.interaction = Interaction::PartialErasing {
            path: vec![world],
            radius,
        };
    }

    fn update_partial_erase(&mut self, position: Vec2) {
        let world = self.camera.screen_to_world(position, self.viewport);
        if let Interaction::PartialErasing { path, radius } = &mut self.interaction {
            // Throttle path density relative to the eraser size.
            let min_step = (*radius * 0.25).max(0.5);
            if path.last().map_or(true, |last| last.distance(world) >= min_step) {
                path.push(world);
            }
        }
    }

    /// Cut the swept-over portions out of all touched strokes, replacing each
    /// affected stroke with its surviving fragments, as one undo step.
    fn commit_partial_erase(&mut self) {
        let (path, radius) = match std::mem::replace(&mut self.interaction, Interaction::Idle) {
            Interaction::PartialErasing { path, radius } => (path, radius),
            other => {
                self.interaction = other;
                return;
            }
        };

        // Phase 1: find affected strokes and their surviving fragment points
        // (immutable borrow of the scene).
        let affected: Vec<(usize, SceneNode, Vec<Vec<StrokePoint>>)> = self
            .document
            .scene
            .nodes()
            .iter()
            .enumerate()
            .filter_map(|(index, node)| match &node.content {
                NodeContent::Stroke(stroke) => stroke
                    .split_by_eraser(&path, radius)
                    .map(|runs| (index, node.clone(), runs)),
                #[allow(unreachable_patterns)]
                _ => None,
            })
            .collect();
        if affected.is_empty() {
            return;
        }

        // Phase 2: build the replacement command, allocating fragment ids.
        let mut removed = Vec::new();
        let mut added = Vec::new();
        for (index, node, runs) in affected {
            let (width, color) = match &node.content {
                NodeContent::Stroke(s) => (s.width, s.color),
                #[allow(unreachable_patterns)]
                _ => continue,
            };
            removed.push(RemovedNode { index, node });
            for run in runs {
                if run.len() >= 2 {
                    let id = self.document.scene.allocate_id();
                    let fragment = Stroke {
                        id,
                        points: run,
                        width,
                        color,
                    };
                    added.push(RemovedNode {
                        index,
                        node: SceneNode::from_stroke(fragment),
                    });
                }
            }
        }

        self.history
            .execute(DocumentCommand::replace(removed, added), &mut self.document);
    }

    // --- Lasso selection --------------------------------------------------

    /// The current selection's ids.
    pub fn selection(&self) -> &[NodeId] {
        &self.selection
    }

    /// World-space bounding box of the current selection, if any.
    pub fn selection_bounds(&self) -> Option<Rect> {
        if self.selection.is_empty() {
            None
        } else {
            self.document.scene.bounds_of(&self.selection)
        }
    }

    /// The in-progress lasso polygon (world space), for previewing.
    pub fn lasso_path(&self) -> Option<&[Vec2]> {
        match &self.interaction {
            Interaction::LassoDrawing { path } => Some(path.as_slice()),
            _ => None,
        }
    }

    /// On primary-down with the lasso tool: grab a handle (scale), grab the
    /// interior (move), or start drawing a new lasso.
    fn begin_lasso(&mut self, position: Vec2) {
        if !self.selection.is_empty() {
            if let Some(pivot) = self.handle_pivot_at(position) {
                let world = self.camera.screen_to_world(position, self.viewport);
                self.interaction = Interaction::ScalingSelection {
                    pivot,
                    start_dist: world.distance(pivot).max(1e-3),
                    applied: 1.0,
                };
                return;
            }
            if self.selection_contains_screen(position) {
                let world = self.camera.screen_to_world(position, self.viewport);
                self.interaction = Interaction::MovingSelection {
                    last: world,
                    net_offset: Vec2::ZERO,
                };
                return;
            }
        }
        // Otherwise start a fresh selection.
        self.selection.clear();
        let world = self.camera.screen_to_world(position, self.viewport);
        self.interaction = Interaction::LassoDrawing { path: vec![world] };
    }

    fn update_lasso(&mut self, position: Vec2) {
        let world = self.camera.screen_to_world(position, self.viewport);
        let min_step = 2.0 / self.camera.zoom;
        let mut affine: Option<(f32, Vec2)> = None;
        match &mut self.interaction {
            Interaction::LassoDrawing { path } => {
                if path.last().map_or(true, |l| l.distance(world) >= min_step) {
                    path.push(world);
                }
            }
            Interaction::MovingSelection { last, net_offset } => {
                let delta = world - *last;
                *last = world;
                *net_offset += delta;
                affine = Some((1.0, delta));
            }
            Interaction::ScalingSelection {
                pivot,
                start_dist,
                applied,
            } => {
                let factor = (world.distance(*pivot) / *start_dist).max(0.05);
                let step = factor / *applied;
                *applied = factor;
                affine = Some((step, *pivot * (1.0 - step)));
            }
            _ => {}
        }
        if let Some((scale, offset)) = affine {
            self.document.scene.apply_affine(&self.selection, scale, offset);
        }
    }

    fn commit_lasso(&mut self) {
        if let Interaction::LassoDrawing { path } =
            std::mem::replace(&mut self.interaction, Interaction::Idle)
        {
            self.selection = if path.len() >= 3 {
                self.document.scene.nodes_in_polygon(&path)
            } else {
                Vec::new()
            };
        }
    }

    fn commit_move(&mut self) {
        if let Interaction::MovingSelection { net_offset, .. } =
            std::mem::replace(&mut self.interaction, Interaction::Idle)
        {
            if net_offset.length_sq() > 1e-6 && !self.selection.is_empty() {
                self.history.push_executed(DocumentCommand::affine(
                    self.selection.clone(),
                    1.0,
                    net_offset,
                ));
            }
        }
    }

    fn commit_scale(&mut self) {
        if let Interaction::ScalingSelection { pivot, applied, .. } =
            std::mem::replace(&mut self.interaction, Interaction::Idle)
        {
            if (applied - 1.0).abs() > 1e-4 && !self.selection.is_empty() {
                self.history.push_executed(DocumentCommand::affine(
                    self.selection.clone(),
                    applied,
                    pivot * (1.0 - applied),
                ));
            }
        }
    }

    /// Delete the current selection (undoable). Used by the Delete/Backspace key.
    pub fn delete_selection(&mut self) {
        if self.selection.is_empty() {
            return;
        }
        self.cancel_interaction();
        let ids = std::mem::take(&mut self.selection);
        let mut removed = Vec::new();
        for id in ids {
            if let Some((index, node)) = self.document.scene.remove_node_indexed(id) {
                removed.push(RemovedNode { index, node });
            }
        }
        if !removed.is_empty() {
            self.history
                .push_executed(DocumentCommand::remove_nodes(removed));
        }
    }

    /// If `position` (screen) is over a selection corner handle, return the
    /// opposite corner in world space to use as the scaling pivot.
    fn handle_pivot_at(&self, position: Vec2) -> Option<Vec2> {
        let bounds = self.selection_bounds()?;
        let tl = bounds.min;
        let br = bounds.max;
        let tr = Vec2::new(br.x, tl.y);
        let bl = Vec2::new(tl.x, br.y);
        // (corner, opposite corner)
        let pairs = [(tl, br), (tr, bl), (br, tl), (bl, tr)];
        let half = HANDLE_SCREEN_SIZE * 0.5;
        for (corner, opposite) in pairs {
            let screen = self.camera.world_to_screen(corner, self.viewport);
            if (screen.x - position.x).abs() <= half && (screen.y - position.y).abs() <= half {
                return Some(opposite);
            }
        }
        None
    }

    /// True if `position` (screen) is inside the selection's bounding box.
    fn selection_contains_screen(&self, position: Vec2) -> bool {
        match self.selection_bounds() {
            Some(bounds) => {
                let min = self.camera.world_to_screen(bounds.min, self.viewport);
                let max = self.camera.world_to_screen(bounds.max, self.viewport);
                Rect::from_corners(min, max).contains(position)
            }
            None => false,
        }
    }

    fn begin_stroke(&mut self, p: PointerEvent) {
        let id = self.document.scene.allocate_id();
        let mut stroke = Stroke::new(id, self.style.width, self.style.color);
        let world = self.camera.screen_to_world(p.position, self.viewport);
        stroke.push(StrokePoint::with_pressure(world, p.pressure));
        self.interaction = Interaction::Drawing(stroke);
    }

    fn extend_stroke(&mut self, p: PointerEvent) {
        // Throttle in screen space so density is independent of zoom level.
        let min_world_dist = MIN_SAMPLE_DISTANCE_PX / self.camera.zoom;
        if let Interaction::Drawing(stroke) = &mut self.interaction {
            let world = self.camera.screen_to_world(p.position, self.viewport);
            let far_enough = stroke
                .points
                .last()
                .map_or(true, |last| last.pos.distance(world) >= min_world_dist);
            if far_enough {
                stroke.push(StrokePoint::with_pressure(world, p.pressure));
            }
        }
    }

    fn finish_stroke(&mut self) {
        if let Interaction::Drawing(stroke) =
            std::mem::replace(&mut self.interaction, Interaction::Idle)
        {
            if !stroke.is_empty() {
                let node = SceneNode::from_stroke(stroke);
                self.history
                    .execute(DocumentCommand::add(node), &mut self.document);
                self.run_detectors();
            }
        }
    }

    /// Test the last two strokes for an equals pair. Returns `true` if they
    /// Returns `true` whenever the last two strokes form an equals pair. Strokes
    /// since `group_start` are split into a **left** box (center x < equals
    /// x-midpoint) and a **right** box (center x ≥ equals x-midpoint); each is
    /// pushed independently so the caller can box "a" and "b" in `a = b`
    /// separately.
    fn detect_equals_on_commit(&mut self) -> bool {
        let strokes: Vec<&whiteboard_core::stroke::Stroke> =
            self.document.scene.strokes().collect();
        let n = strokes.len();
        if n < 2 {
            return false;
        }
        let Some(eq_match) =
            detect_equals_pair(strokes[n - 2], strokes[n - 1], &EqualsConfig::default())
        else {
            return false;
        };

        // An equals sign has nothing between its two bars: reject if any other
        // stroke sits vertically in the gap between them and overlaps them in x
        // (e.g. the body of a fraction or a digit drawn between).
        if let (Some(ba), Some(bb)) = (strokes[n - 2].bounds(), strokes[n - 1].bounds()) {
            let (top, bottom) = if ba.max.y <= bb.max.y { (ba, bb) } else { (bb, ba) };
            let gap_lo = top.max.y;
            let gap_hi = bottom.min.y;
            let x_lo = ba.min.x.min(bb.min.x);
            let x_hi = ba.max.x.max(bb.max.x);
            let between = strokes[..n - 2].iter().any(|s| {
                s.bounds().is_some_and(|sb| {
                    let cy = (sb.min.y + sb.max.y) * 0.5;
                    let cx = (sb.min.x + sb.max.x) * 0.5;
                    cy > gap_lo && cy < gap_hi && cx > x_lo && cx < x_hi
                })
            });
            if between {
                return false;
            }
        }

        // Vertical midpoint of the equals sign used as the left/right divider.
        let split_x = (eq_match.bounds.min.x + eq_match.bounds.max.x) * 0.5;

        // Capture the two bars' geometry now (while the borrow is live) so we can
        // straighten them into clean rules after the box bookkeeping below.
        let bar_a = (strokes[n - 2].id, strokes[n - 2].bounds());
        let bar_b = (strokes[n - 1].id, strokes[n - 1].bounds());

        let group_end = n - 2;
        let boxes_start = self.content_boxes.len();
        if group_end > self.group_start {
            // Split the operands by side of the equals sign.
            let mut left: Vec<&Stroke> = Vec::new();
            let mut right: Vec<&Stroke> = Vec::new();
            for s in &strokes[self.group_start..group_end] {
                if let Some(b) = s.bounds() {
                    if (b.min.x + b.max.x) * 0.5 < split_x {
                        left.push(*s);
                    } else {
                        right.push(*s);
                    }
                }
            }
            // Each side keeps only the cluster of the stroke nearest the equals,
            // so a far old cluster on that side is excluded (scrapped but kept).
            let left_box = cluster_side_box(&mut self.clusters, &left, true);
            let right_box = cluster_side_box(&mut self.clusters, &right, false);
            if let Some((bounds, strokes)) = left_box {
                self.push_content_box(bounds, strokes);
            }
            if let Some((bounds, strokes)) = right_box {
                self.push_content_box(bounds, strokes);
            }
        }

        // Clean up the handwritten bars into straight, equal-length black rules
        // matching the typeset look of the rendered LaTeX.
        self.straighten_equals_bars(bar_a, bar_b);

        let prev_group_start = self.group_start;
        self.group_start = n;
        // Remember enough to revoke if the very next stroke lands between the bars.
        self.pending_equals_x = Some((
            eq_match.bounds.min.x,
            eq_match.bounds.max.x,
            boxes_start,
            prev_group_start,
        ));
        true
    }

    /// All content boxes accumulated so far, one per detected equals sign.
    pub fn content_boxes(&self) -> &[ContentBox] {
        &self.content_boxes
    }

    /// Push a content box and enqueue a matching recognition job. Both lists
    /// grow together so a revoked box can drop its pending job by bounds.
    fn push_content_box(&mut self, bounds: Rect, strokes: Vec<Stroke>) {
        self.content_boxes.push(ContentBox { bounds });
        self.pending_recognitions
            .push(RecognitionJob { bounds, strokes });
    }

    /// Replace the two detected equals-sign strokes (given as `(id, bounds)`)
    /// with clean horizontal rules: both span the bars' combined x-range, each
    /// sits at its bar's center y, and they share a black color and a rule
    /// thickness proportional to the gap — matching the typeset LaTeX rendering.
    fn straighten_equals_bars(
        &mut self,
        bar_a: (NodeId, Option<Rect>),
        bar_b: (NodeId, Option<Rect>),
    ) {
        let (Some(ba), Some(bb)) = (bar_a.1, bar_b.1) else {
            return;
        };
        let x_lo = ba.min.x.min(bb.min.x);
        let x_hi = ba.max.x.max(bb.max.x);
        let y_a = (ba.min.y + ba.max.y) * 0.5;
        let y_b = (bb.min.y + bb.max.y) * 0.5;
        // Rule weight scales with the gap between the bars (clamped to stay visible).
        let width = ((y_a - y_b).abs() * 0.18).max(1.5);

        for (id, y) in [(bar_a.0, y_a), (bar_b.0, y_b)] {
            if let Some(s) = self.document.scene.stroke_mut(id) {
                s.points = vec![
                    StrokePoint::new(Vec2::new(x_lo, y)),
                    StrokePoint::new(Vec2::new(x_hi, y)),
                ];
                s.width = width;
                s.color = Color::BLACK;
            }
        }
    }

    /// Drain the queued recognition jobs. The frontend calls this each frame and
    /// runs recognition off the hot path, then reports results back via
    /// [`Engine::apply_recognition`].
    pub fn take_pending_recognitions(&mut self) -> Vec<RecognitionJob> {
        std::mem::take(&mut self.pending_recognitions)
    }

    /// Completed recognitions, for the frontend to draw as LaTeX.
    pub fn recognized(&self) -> &[RecognizedExpr] {
        &self.recognized
    }

    /// World-space bounds of the expression currently being edited, if any. The
    /// frontend uses this to anchor the floating "revert" control.
    pub fn editing_bounds(&self) -> Option<Rect> {
        self.edit_session.as_ref().map(|s| s.bounds)
    }

    /// Apply a recognition result: remove the recognized strokes from the scene,
    /// drop the (now-redundant) content box covering them, and record the LaTeX
    /// for display. Stroke-index bookkeeping for the detectors is shifted to
    /// account for the removed strokes.
    ///
    /// Note: removal is direct (not part of undo history) since recognition is an
    /// asynchronous background action.
    pub fn apply_recognition(
        &mut self,
        stroke_ids: &[NodeId],
        bounds: Rect,
        latex: String,
        svg: String,
    ) {
        // An edit re-recognition: apply with edit semantics (retain strokes for
        // further editing, no content-box position assumptions).
        if let Some(pos) = self.pending_edits.iter().position(|e| e.submit_bounds == bounds) {
            let edit = self.pending_edits.remove(pos);
            self.apply_edit_success(edit, latex, svg);
            return;
        }

        // Ignore stale results: if the box was revoked/reverted while the
        // recognition was in flight, its content box no longer exists.
        let Some(pos) = self.content_boxes.iter().position(|c| c.bounds == bounds) else {
            return;
        };

        // Snapshot the strokes before removing them so the recognized expression
        // can be edited (and re-recognized) later.
        let ids: HashSet<NodeId> = stroke_ids.iter().copied().collect();
        let strokes: Vec<Stroke> = self
            .document
            .scene
            .strokes()
            .filter(|s| ids.contains(&s.id))
            .cloned()
            .collect();

        let mut removed = 0usize;
        for &id in stroke_ids {
            if self.document.scene.remove_node(id).is_some() {
                removed += 1;
            }
        }

        // Drop the content box that framed these strokes.
        self.content_boxes.remove(pos);

        // Removed strokes all preceded the current group/line cursors, so shift
        // those indices down by however many were actually removed.
        self.group_start = self.group_start.saturating_sub(removed);
        self.line_start = self.line_start.saturating_sub(removed);

        if !latex.is_empty() {
            self.recognized.push(RecognizedExpr {
                bounds,
                latex,
                svg,
                strokes,
            });
        }
    }

    /// Dismiss a recognition without converting: remove the content box framing
    /// the strokes but leave the handwriting untouched. Used when recognition
    /// confidence is too low to trust.
    pub fn dismiss_recognition(&mut self, bounds: Rect) {
        // A low-confidence edit re-recognition reverts to the prior result rather
        // than simply dropping the box.
        if let Some(pos) = self.pending_edits.iter().position(|e| e.submit_bounds == bounds) {
            let edit = self.pending_edits.remove(pos);
            self.revert_edit(edit);
            return;
        }
        if let Some(pos) = self.content_boxes.iter().position(|c| c.bounds == bounds) {
            self.content_boxes.remove(pos);
        }
    }

    /// Called after every stroke commit. Runs equals detection first; if the
    /// last two strokes form an equals pair (regardless of whether the threshold
    /// produced a box), line tracking is reset past the bars so the Y gap between
    /// them never looks like a line break. Only when no pair is found does line
    /// detection run.
    fn run_detectors(&mut self) {
        self.update_clusters();
        // Editing a previously recognized expression takes precedence: if the
        // latest stroke starts, extends, or ends an edit, it's fully consumed
        // here and normal equals/line detection is skipped for it.
        if self.handle_edit_session() {
            return;
        }
        let matched = self.detect_equals_on_commit();
        if matched {
            let n = self.document.scene.strokes().count();
            self.line_start = n;
            self.current_line_y = None;
            // An equals settles the current line context.
            self.watched_line_box = None;
        } else {
            // Check if this stroke lands between the most recent equals bars.
            // If so, the user is writing inside the `=` (e.g. ≠ scratch-out),
            // so revoke the boxes that equals detection just pushed.
            self.maybe_revoke_equals_boxes();
            self.check_line_on_commit();
        }
        // After any commit, a divider drawn in the watched gap reverts the
        // optimistic conversion of the most recent line.
        self.maybe_revert_watched_line();
    }

    /// If the latest stroke's center x falls within the preceding equals sign's
    /// x-range, remove the content boxes that detection pushed for that sign so
    /// they don't misleadingly frame content the user is actively editing.
    fn maybe_revoke_equals_boxes(&mut self) {
        let Some((eq_min_x, eq_max_x, boxes_start, prev_group_start)) = self.pending_equals_x
        else {
            return;
        };
        // Only acts on the stroke immediately after the equals sign.
        self.pending_equals_x = None;

        let latest = self.document.scene.strokes().last();
        let Some(s) = latest else { return };
        let Some(b) = s.bounds() else { return };
        let center_x = (b.min.x + b.max.x) * 0.5;

        if center_x >= eq_min_x && center_x <= eq_max_x {
            // Capture the bounds being revoked so any not-yet-drained recognition
            // jobs for them can be dropped too.
            let revoked: Vec<Rect> = self.content_boxes[boxes_start..]
                .iter()
                .map(|c| c.bounds)
                .collect();
            self.content_boxes.truncate(boxes_start);
            self.pending_recognitions
                .retain(|j| !revoked.iter().any(|r| *r == j.bounds));
            // Restore group_start so the equals bars and their preceding strokes
            // are re-included in the next group.
            self.group_start = prev_group_start;
        }
    }

    /// Called after every stroke commit. Compares the new stroke's Y range
    /// against the running current-line Y band. On a line break it boxes (and
    /// converts) the completed line **immediately**, and records it as the
    /// watched line so a later divider in the gap can revert it.
    fn check_line_on_commit(&mut self) {
        // Decide what (if anything) to box, mutating only individual fields while
        // the immutable scene borrow is held; the actual box push happens after.
        let new_box: Option<(Rect, Vec<Stroke>, f32, f32)>;
        {
            let strokes: Vec<&whiteboard_core::stroke::Stroke> =
                self.document.scene.strokes().collect();
            let n = strokes.len();
            if n == 0 {
                return;
            }
            let latest = strokes[n - 1];
            let Some(lb) = latest.bounds() else { return };

            if let Some((line_y_min, line_y_max)) = self.current_line_y {
                if is_new_line(latest, line_y_min, line_y_max, &LineConfig::default()) {
                    // Seal the previous line — box strokes from line_start..n-1,
                    // but only those in the same spatial cluster as the line's
                    // last stroke (far, disconnected strokes are scrapped).
                    let mut staged: Option<(Rect, Vec<Stroke>)> = None;
                    if n - 1 > self.line_start {
                        let anchor_root = self.clusters.find(strokes[n - 2].id);
                        let mut bounds: Option<Rect> = None;
                        let mut line_strokes: Vec<Stroke> = Vec::new();
                        for s in &strokes[self.line_start..n - 1] {
                            if self.clusters.find(s.id) != anchor_root {
                                continue;
                            }
                            if let Some(b) = s.bounds() {
                                bounds = Some(match bounds {
                                    Some(acc) => Rect {
                                        min: acc.min.min(b.min),
                                        max: acc.max.max(b.max),
                                    },
                                    None => b,
                                });
                                line_strokes.push((*s).clone());
                            }
                        }
                        staged = bounds.map(|b| (b, line_strokes));
                    }
                    self.line_start = n - 1;
                    // Advance group_start too so the next equals content box
                    // only covers strokes since this line break.
                    self.group_start = self.line_start;
                    self.current_line_y = Some((lb.min.y, lb.max.y));
                    new_box = staged.map(|(b, s)| (b, s, line_y_max, lb.min.y));
                } else {
                    // Extend the current line's Y band.
                    self.current_line_y =
                        Some((line_y_min.min(lb.min.y), line_y_max.max(lb.max.y)));
                    new_box = None;
                }
            } else {
                self.current_line_y = Some((lb.min.y, lb.max.y));
                new_box = None;
            }
        }

        if let Some((bounds, line_strokes, gap_lo, gap_hi)) = new_box {
            // Optimistically box + convert now; watch the gap until the next line
            // break. Keep a copy of the strokes so the conversion can be reverted.
            self.watched_line_box = Some(WatchedLineBox {
                bounds,
                strokes: line_strokes.clone(),
                gap_lo,
                gap_hi,
            });
            self.push_content_box(bounds, line_strokes);
        }
    }

    /// If a horizontal divider now sits in the watched line's gap (intersecting
    /// it horizontally), revert that line's optimistic conversion: remove its
    /// box / pending recognition / recognized LaTeX and restore the original
    /// handwriting to the scene.
    fn maybe_revert_watched_line(&mut self) {
        let Some(w) = self.watched_line_box.as_ref() else {
            return;
        };
        let (gap_lo, gap_hi, wbounds) = (w.gap_lo, w.gap_hi, w.bounds);
        let cfg = FractionConfig::default();
        let divider = self.document.scene.strokes().any(|s| {
            s.bounds().is_some_and(|b| {
                let cy = (b.min.y + b.max.y) * 0.5;
                if cy <= gap_lo || cy >= gap_hi {
                    return false;
                }
                if !is_horizontal_divider(s, &cfg) {
                    return false;
                }
                let overlap =
                    (b.max.x.min(wbounds.max.x) - b.min.x.max(wbounds.min.x)).max(0.0);
                overlap >= cfg.min_x_overlap_ratio * b.width().min(wbounds.width()).max(1.0)
            })
        });
        if divider {
            self.revert_watched_line();
        }
    }

    /// Undo the watched line's conversion (see [`Self::maybe_revert_watched_line`]).
    fn revert_watched_line(&mut self) {
        let Some(w) = self.watched_line_box.take() else {
            return;
        };
        let bounds = w.bounds;

        // Drop this line's outputs: pending box, queued job, and rendered LaTeX.
        self.content_boxes.retain(|c| c.bounds != bounds);
        self.pending_recognitions.retain(|j| j.bounds != bounds);
        self.recognized.retain(|r| r.bounds != bounds);

        // Restore any strokes recognition already removed, re-inserting them just
        // before the current line so the line region stays contiguous.
        let present: HashSet<NodeId> = self.document.scene.strokes().map(|s| s.id).collect();
        let mut insert_at = self.line_start.min(self.document.scene.len());
        for s in &w.strokes {
            if !present.contains(&s.id) {
                self.document
                    .scene
                    .insert_node(insert_at, SceneNode::from_stroke(s.clone()));
                insert_at += 1;
            }
        }

        // The reverted strokes rejoin the current region: move the cursors back
        // to where they start and re-establish the line band over the region.
        let ids: HashSet<NodeId> = w.strokes.iter().map(|s| s.id).collect();
        let start = self
            .document
            .scene
            .strokes()
            .position(|s| ids.contains(&s.id))
            .unwrap_or(self.line_start);
        self.group_start = start;
        self.line_start = start;
        self.pending_equals_x = None;

        let mut band: Option<(f32, f32)> = None;
        for s in self.document.scene.strokes().skip(start) {
            if let Some(b) = s.bounds() {
                band = Some(match band {
                    Some((lo, hi)) => (lo.min(b.min.y), hi.max(b.max.y)),
                    None => (b.min.y, b.max.y),
                });
            }
        }
        self.current_line_y = band;
    }

    /// Add the most recent stroke to the spatial cluster DSU, unioning it with
    /// every existing stroke it sits close to. A stroke far from all others stays
    /// a singleton — dropping out of the tracked box — until a bridging stroke
    /// later connects it.
    fn update_clusters(&mut self) {
        let strokes: Vec<&whiteboard_core::stroke::Stroke> =
            self.document.scene.strokes().collect();
        let Some(latest) = strokes.last() else { return };
        let latest_id = latest.id;
        // Collect close neighbors first, then union (disjoint from the borrow).
        let neighbors: Vec<NodeId> = strokes[..strokes.len() - 1]
            .iter()
            .filter(|s| strokes_close(latest, s, CLUSTER_CONNECT_FACTOR))
            .map(|s| s.id)
            .collect();
        self.clusters.add(latest_id);
        for id in neighbors {
            self.clusters.union(latest_id, id);
        }
    }

    // --- Editing a recognized expression -----------------------------------

    /// Drive editing of an already-recognized expression from the latest stroke.
    ///
    /// Returns `true` if the stroke was consumed by the edit machinery (so the
    /// caller skips normal detection). Handles three cases:
    /// * an active session whose box the stroke **continues** → add it to the set;
    /// * an active session the stroke **leaves** → submit the set for
    ///   re-recognition, and treat the stroke as the start of fresh writing;
    /// * no session, but the stroke **begins** one (intersects a recognized box,
    ///   or sits very close beside it) → enter an edit session.
    fn handle_edit_session(&mut self) -> bool {
        // Bounds + id of the just-committed stroke (drop the scene borrow after).
        let (latest_id, sb) = match self.document.scene.strokes().last() {
            Some(s) => match s.bounds() {
                Some(b) => (s.id, b),
                None => return false,
            },
            None => return false,
        };
        let cfg = EditConfig::default();

        if let Some(session) = self.edit_session.as_ref() {
            let box_bounds = session.bounds;
            if edit_continues(sb, box_bounds, &cfg) {
                // Grow the set and the box; keep tracking against the new extent.
                let session = self.edit_session.as_mut().unwrap();
                session.member_ids.push(latest_id);
                session.bounds = union_rect(session.bounds, sb);
            } else {
                // The stroke left the box: recalculate the box, and let this
                // stroke begin a fresh line/group of normal writing.
                self.finalize_edit_session();
                let n = self.document.scene.strokes().count();
                self.group_start = n.saturating_sub(1);
                self.line_start = n.saturating_sub(1);
                self.current_line_y = Some((sb.min.y, sb.max.y));
            }
            return true;
        }

        // No active session: does this stroke begin one? An intersecting stroke
        // always starts an edit and is treated as a non-rendered *indicator* (it
        // means "edit this", not content). A stroke that merely sits very close
        // beside the box (vertically overlapping) also starts an edit, but it is
        // real content — the appended-symbol case.
        let mut begin: Option<(usize, bool)> = None;
        for (i, r) in self.recognized.iter().enumerate() {
            if sb.intersects(&r.bounds) {
                begin = Some((i, true)); // intersection → indicator
                break;
            }
            if edit_begins_append(sb, r.bounds, &cfg) {
                begin = Some((i, false)); // close beside → kept content
                break;
            }
        }
        let Some((idx, indicator)) = begin else {
            return false;
        };
        self.begin_edit_session(idx, latest_id, sb, indicator);
        true
    }

    /// Enter an edit of `recognized[idx]`: remove its typeset rendering, restore
    /// its original handwriting to the scene, and seed the edit set.
    ///
    /// When `indicator` is true the triggering stroke was an *intersecting* one —
    /// a gesture meaning "edit this", not content — so it is discarded (never
    /// rendered) and left out of the set. When false (the close-beside case) the
    /// stroke is real content and joins the set.
    fn begin_edit_session(
        &mut self,
        idx: usize,
        trigger_id: NodeId,
        trigger_bounds: Rect,
        indicator: bool,
    ) {
        let old = self.recognized.remove(idx);

        // An indicator stroke is just an edit gesture: drop it from the scene.
        if indicator {
            self.document.scene.remove_node(trigger_id);
        }

        // Restore the original strokes. For the kept-content case, slot them just
        // *before* the triggering stroke (the last node) so order reads
        // originals-then-new; for the indicator case the trigger is gone, so
        // simply append them.
        let present: HashSet<NodeId> = self.document.scene.strokes().map(|s| s.id).collect();
        let mut insert_at = if indicator {
            self.document.scene.len()
        } else {
            self.document.scene.len().saturating_sub(1)
        };
        let mut original_ids = Vec::with_capacity(old.strokes.len());
        for s in &old.strokes {
            original_ids.push(s.id);
            if !present.contains(&s.id) {
                self.document
                    .scene
                    .insert_node(insert_at, SceneNode::from_stroke(s.clone()));
                insert_at += 1;
            }
        }

        let mut member_ids = original_ids.clone();
        let bounds = if indicator {
            old.bounds
        } else {
            member_ids.push(trigger_id);
            union_rect(old.bounds, trigger_bounds)
        };
        self.edit_session = Some(EditSession {
            old,
            member_ids,
            original_ids,
            bounds,
        });

        // Editing churns the scene; restart normal line/group tracking so it
        // doesn't span the edited region.
        let n = self.document.scene.strokes().count();
        self.group_start = n;
        self.line_start = n;
        self.current_line_y = None;
        self.pending_equals_x = None;
        self.watched_line_box = None;
    }

    /// Submit the active edit's stroke set for re-recognition. The result is
    /// applied asynchronously via [`Engine::apply_recognition`] (success) or
    /// [`Engine::dismiss_recognition`] (low confidence → revert).
    fn finalize_edit_session(&mut self) {
        let Some(session) = self.edit_session.take() else {
            return;
        };
        // Collect the member strokes in scene (z) order, recomputing exact bounds.
        let members: HashSet<NodeId> = session.member_ids.iter().copied().collect();
        let strokes: Vec<Stroke> = self
            .document
            .scene
            .strokes()
            .filter(|s| members.contains(&s.id))
            .cloned()
            .collect();
        if strokes.is_empty() {
            return;
        }
        let bounds = strokes
            .iter()
            .filter_map(|s| s.bounds())
            .reduce(union_rect)
            .unwrap_or(session.bounds);

        // Drive recognition through the normal queue (so the box renders while it
        // runs), and record the edit so the result is applied with edit semantics.
        self.content_boxes.push(ContentBox { bounds });
        self.pending_recognitions
            .push(RecognitionJob { bounds, strokes });
        self.pending_edits.push(PendingEdit {
            submit_bounds: bounds,
            old: session.old,
            member_ids: session.member_ids,
            original_ids: session.original_ids,
        });
    }

    /// Apply a successful edit re-recognition: remove all edit strokes, frame the
    /// new result, and retain the strokes so the expression can be edited again.
    fn apply_edit_success(&mut self, edit: PendingEdit, latex: String, svg: String) {
        let bounds = edit.submit_bounds;
        // Snapshot the member strokes before removing them (for future edits).
        let members: HashSet<NodeId> = edit.member_ids.iter().copied().collect();
        let strokes: Vec<Stroke> = self
            .document
            .scene
            .strokes()
            .filter(|s| members.contains(&s.id))
            .cloned()
            .collect();

        let mut removed = 0usize;
        for &id in &edit.member_ids {
            if self.document.scene.remove_node(id).is_some() {
                removed += 1;
            }
        }
        self.content_boxes.retain(|c| c.bounds != bounds);
        self.pending_recognitions.retain(|j| j.bounds != bounds);
        self.group_start = self.group_start.saturating_sub(removed);
        self.line_start = self.line_start.saturating_sub(removed);

        if latex.is_empty() {
            // Nothing came back; fall back to the prior result rather than losing it.
            self.recognized.push(edit.old);
        } else {
            self.recognized.push(RecognizedExpr {
                bounds,
                latex,
                svg,
                strokes,
            });
        }
    }

    /// Revert a low-confidence edit re-recognition: re-show the previous typeset
    /// result, drop the restored original handwriting, but keep the user's newly
    /// drawn strokes on the canvas.
    fn revert_edit(&mut self, edit: PendingEdit) {
        let bounds = edit.submit_bounds;
        self.content_boxes.retain(|c| c.bounds != bounds);
        self.pending_recognitions.retain(|j| j.bounds != bounds);

        let mut removed = 0usize;
        for &id in &edit.original_ids {
            if self.document.scene.remove_node(id).is_some() {
                removed += 1;
            }
        }
        self.group_start = self.group_start.saturating_sub(removed);
        self.line_start = self.line_start.saturating_sub(removed);

        // Restore the previous recognized expression unchanged.
        self.recognized.push(edit.old);
    }

    /// Manually abort the in-progress edit (the floating revert control): discard
    /// every stroke in the edit set — the restored handwriting *and* anything
    /// added during the session — and re-show the previous typeset result
    /// untouched. A no-op if no edit is active.
    pub fn revert_edit_session(&mut self) {
        let Some(session) = self.edit_session.take() else {
            return;
        };
        let mut removed = 0usize;
        for &id in &session.member_ids {
            if self.document.scene.remove_node(id).is_some() {
                removed += 1;
            }
        }
        self.group_start = self.group_start.saturating_sub(removed);
        self.line_start = self.line_start.saturating_sub(removed);
        self.recognized.push(session.old);
    }

    /// Programmatically insert an equals sign centered at the current cursor
    /// position in world space, using the active pen style. Commits both bars as
    /// separate undoable steps, then runs equals detection — so a content box is
    /// produced for anything written since the last `=`.
    ///
    /// Half-width and half-gap are in world units and chosen to match typical
    /// freehand lettering at 1:1 zoom.
    pub fn insert_equals_at_cursor(&mut self) {
        let center = self.camera.screen_to_world(self.cursor_screen, self.viewport);
        let half_w: f32 = 40.0;
        let half_gap: f32 = 10.0;

        let make_bar = |scene: &mut crate::scene::Scene, y: f32, style: StrokeStyle| {
            let id = scene.allocate_id();
            Stroke {
                id,
                points: vec![
                    StrokePoint::new(Vec2::new(center.x - half_w, y)),
                    StrokePoint::new(Vec2::new(center.x + half_w, y)),
                ],
                width: style.width,
                color: style.color,
            }
        };

        let top = make_bar(&mut self.document.scene, center.y - half_gap, self.style);
        self.history.execute(
            DocumentCommand::add(SceneNode::from_stroke(top)),
            &mut self.document,
        );

        let bottom = make_bar(&mut self.document.scene, center.y + half_gap, self.style);
        self.history.execute(
            DocumentCommand::add(SceneNode::from_stroke(bottom)),
            &mut self.document,
        );

        self.run_detectors();
    }

    /// End any in-progress interaction. Changes already applied to the document
    /// (erase, move, scale) are committed so they stay undoable; in-progress
    /// strokes and lasso outlines are discarded.
    fn cancel_interaction(&mut self) {
        match &self.interaction {
            Interaction::Erasing { .. } => self.commit_erase(),
            Interaction::MovingSelection { .. } => self.commit_move(),
            Interaction::ScalingSelection { .. } => self.commit_scale(),
            _ => self.interaction = Interaction::Idle,
        }
    }

    // --- Document commands -------------------------------------------------

    /// Undo the most recent change.
    pub fn undo(&mut self) {
        self.cancel_interaction();
        self.history.undo(&mut self.document);
    }

    /// Redo the most recently undone change.
    pub fn redo(&mut self) {
        self.cancel_interaction();
        self.history.redo(&mut self.document);
    }

    /// Clear the canvas (undoable). No-op on an already empty scene.
    pub fn clear(&mut self) {
        self.cancel_interaction();
        self.selection.clear();
        self.content_boxes.clear();
        self.group_start = 0;

        self.line_start = 0;
        self.current_line_y = None;
        self.pending_equals_x = None;
        self.pending_recognitions.clear();
        self.recognized.clear();
        self.watched_line_box = None;
        self.clusters.clear();
        self.edit_session = None;
        self.pending_edits.clear();
        if !self.document.scene.is_empty() {
            self.history
                .execute(DocumentCommand::clear(), &mut self.document);
        }
    }

    // --- Persistence -------------------------------------------------------

    /// Serialize the current document to JSON.
    pub fn to_json(&self) -> Result<String, PersistError> {
        persistence::to_json(&self.document)
    }

    /// Replace the current document with one parsed from JSON. On success the
    /// undo history is cleared and any in-progress interaction is dropped.
    pub fn load_json(&mut self, json: &str) -> Result<(), PersistError> {
        let document = persistence::from_json(json)?;
        self.document = document;
        self.history.clear();
        self.interaction = Interaction::Idle;
        self.selection.clear();
        self.content_boxes.clear();
        self.group_start = 0;

        self.line_start = 0;
        self.current_line_y = None;
        self.pending_equals_x = None;
        self.pending_recognitions.clear();
        self.recognized.clear();
        self.watched_line_box = None;
        self.clusters.clear();
        self.edit_session = None;
        self.pending_edits.clear();
        Ok(())
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

/// The smallest rectangle covering both `a` and `b`.
fn union_rect(a: Rect, b: Rect) -> Rect {
    Rect {
        min: a.min.min(b.min),
        max: a.max.max(b.max),
    }
}

/// Center x of a stroke's bounding box (0 for an empty stroke).
fn stroke_center_x(s: &Stroke) -> f32 {
    s.bounds().map(|b| (b.min.x + b.max.x) * 0.5).unwrap_or(0.0)
}

/// True if `s` is a flat, near-horizontal rule (a candidate fraction divider),
/// per the slope and height-vs-width thresholds in `cfg`.
fn is_horizontal_divider(s: &Stroke, cfg: &FractionConfig) -> bool {
    let Some(b) = s.bounds() else {
        return false;
    };
    let w = b.width();
    let h = b.height();
    if w <= f32::EPSILON || h > cfg.max_height_ratio * w {
        return false;
    }
    match s.points.as_slice() {
        [first, .., last] => {
            let dx = (last.pos.x - first.pos.x).abs();
            let dy = (last.pos.y - first.pos.y).abs();
            dx > f32::EPSILON && dy / dx <= cfg.max_slope
        }
        _ => false,
    }
}

/// Box one side of an equals sign, keeping only the strokes in the same cluster
/// as the side's stroke nearest the sign — so a far, separately-clustered group
/// on that side is left out. `near_is_max` selects the anchor by center x:
/// `true` for the left side (nearest the sign = largest x), `false` for the right.
fn cluster_side_box(
    clusters: &mut StrokeClusters,
    cands: &[&Stroke],
    near_is_max: bool,
) -> Option<(Rect, Vec<Stroke>)> {
    let anchor = cands.iter().copied().reduce(|a, b| {
        let take_b = if near_is_max {
            stroke_center_x(b) > stroke_center_x(a)
        } else {
            stroke_center_x(b) < stroke_center_x(a)
        };
        if take_b {
            b
        } else {
            a
        }
    })?;
    let root = clusters.find(anchor.id);

    let mut bounds: Option<Rect> = None;
    let mut out: Vec<Stroke> = Vec::new();
    for s in cands {
        if clusters.find(s.id) != root {
            continue;
        }
        if let Some(b) = s.bounds() {
            bounds = Some(match bounds {
                Some(acc) => Rect {
                    min: acc.min.min(b.min),
                    max: acc.max.max(b.max),
                },
                None => b,
            });
            out.push((*s).clone());
        }
    }
    bounds.map(|b| (b, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use whiteboard_core::geometry::Vec2;
    use whiteboard_core::input::PointerDevice;
    use whiteboard_core::tool::Tool;

    fn vp() -> Viewport {
        Viewport::new(800.0, 600.0)
    }

    fn primary(engine: &mut Engine, phase: PointerPhase, at: Vec2) {
        engine.handle_input(InputEvent::pointer(
            PointerDevice::Mouse,
            PointerButton::Primary,
            phase,
            at,
            1.0,
        ));
    }

    /// Draw a stroke via three primary-button events.
    fn draw_stroke(engine: &mut Engine, a: Vec2, b: Vec2) {
        engine.handle_input(InputEvent::pointer(
            PointerDevice::Mouse,
            PointerButton::Primary,
            PointerPhase::Begin,
            a,
            1.0,
        ));
        engine.handle_input(InputEvent::pointer(
            PointerDevice::Mouse,
            PointerButton::Primary,
            PointerPhase::Update,
            b,
            1.0,
        ));
        engine.handle_input(InputEvent::pointer(
            PointerDevice::Mouse,
            PointerButton::Primary,
            PointerPhase::End,
            b,
            1.0,
        ));
    }

    #[test]
    fn drawing_adds_a_stroke() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        draw_stroke(&mut engine, Vec2::new(100.0, 100.0), Vec2::new(200.0, 180.0));
        assert_eq!(engine.document().scene.len(), 1);
        assert!(engine.can_undo());
    }

    #[test]
    fn undo_redo_round_trips() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        draw_stroke(&mut engine, Vec2::new(0.0, 0.0), Vec2::new(50.0, 50.0));
        draw_stroke(&mut engine, Vec2::new(60.0, 60.0), Vec2::new(90.0, 90.0));
        assert_eq!(engine.document().scene.len(), 2);

        engine.undo();
        assert_eq!(engine.document().scene.len(), 1);
        engine.undo();
        assert_eq!(engine.document().scene.len(), 0);
        assert!(!engine.can_undo());

        engine.redo();
        engine.redo();
        assert_eq!(engine.document().scene.len(), 2);
        assert!(!engine.can_redo());
    }

    #[test]
    fn clear_is_undoable() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        draw_stroke(&mut engine, Vec2::new(0.0, 0.0), Vec2::new(50.0, 50.0));
        engine.clear();
        assert!(engine.document().scene.is_empty());
        engine.undo();
        assert_eq!(engine.document().scene.len(), 1);
    }

    #[test]
    fn save_load_preserves_scene() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        draw_stroke(&mut engine, Vec2::new(10.0, 20.0), Vec2::new(30.0, 40.0));
        let json = engine.to_json().expect("serialize");

        let mut loaded = Engine::new();
        loaded.load_json(&json).expect("deserialize");
        assert_eq!(loaded.document().scene.len(), 1);
        // History is reset after a load.
        assert!(!loaded.can_undo());
    }

    #[test]
    fn eraser_removes_stroke_and_is_undoable() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        // With the default camera, world == screen - viewport.center().
        draw_stroke(&mut engine, Vec2::new(400.0, 300.0), Vec2::new(440.0, 300.0));
        draw_stroke(&mut engine, Vec2::new(400.0, 100.0), Vec2::new(440.0, 100.0));
        assert_eq!(engine.document().scene.len(), 2);

        engine.set_tool(Tool::Eraser);
        // A single click-drag over the first stroke.
        primary(&mut engine, PointerPhase::Begin, Vec2::new(420.0, 300.0));
        primary(&mut engine, PointerPhase::End, Vec2::new(420.0, 300.0));
        assert_eq!(engine.document().scene.len(), 1);

        // The whole gesture is one undo step.
        engine.undo();
        assert_eq!(engine.document().scene.len(), 2);
        engine.redo();
        assert_eq!(engine.document().scene.len(), 1);
    }

    #[test]
    fn eraser_misses_empty_space() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        draw_stroke(&mut engine, Vec2::new(400.0, 300.0), Vec2::new(440.0, 300.0));
        engine.set_tool(Tool::Eraser);
        primary(&mut engine, PointerPhase::Begin, Vec2::new(700.0, 550.0));
        primary(&mut engine, PointerPhase::End, Vec2::new(700.0, 550.0));
        // Erasing empty space leaves the stroke in place.
        assert_eq!(engine.document().scene.len(), 1);
    }

    #[test]
    fn partial_eraser_splits_a_stroke_into_fragments() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        // A long horizontal stroke: world (0,0)..(200,0).
        draw_stroke(&mut engine, Vec2::new(400.0, 300.0), Vec2::new(600.0, 300.0));
        assert_eq!(engine.document().scene.len(), 1);

        engine.set_tool(Tool::AreaEraser);
        // Tap the middle of the stroke (world ~(100,0)).
        primary(&mut engine, PointerPhase::Begin, Vec2::new(500.0, 300.0));
        primary(&mut engine, PointerPhase::End, Vec2::new(500.0, 300.0));

        // The stroke is cut into two surviving fragments.
        assert_eq!(engine.document().scene.len(), 2);

        // The whole cut is a single undo step that restores the original stroke.
        engine.undo();
        assert_eq!(engine.document().scene.len(), 1);
        engine.redo();
        assert_eq!(engine.document().scene.len(), 2);
    }

    #[test]
    fn partial_eraser_can_remove_a_whole_short_stroke() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        // A short stroke fully inside the eraser radius: world (0,0)..(16,0).
        draw_stroke(&mut engine, Vec2::new(400.0, 300.0), Vec2::new(416.0, 300.0));
        engine.set_tool(Tool::AreaEraser);
        primary(&mut engine, PointerPhase::Begin, Vec2::new(408.0, 300.0));
        primary(&mut engine, PointerPhase::End, Vec2::new(408.0, 300.0));
        assert_eq!(engine.document().scene.len(), 0);
        engine.undo();
        assert_eq!(engine.document().scene.len(), 1);
    }

    #[test]
    fn partial_eraser_leaves_untouched_strokes_alone() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        draw_stroke(&mut engine, Vec2::new(400.0, 300.0), Vec2::new(600.0, 300.0));
        engine.set_tool(Tool::AreaEraser);
        // Erase far from the stroke.
        primary(&mut engine, PointerPhase::Begin, Vec2::new(450.0, 550.0));
        primary(&mut engine, PointerPhase::End, Vec2::new(450.0, 550.0));
        assert_eq!(engine.document().scene.len(), 1);
        assert!(!engine.can_redo());
    }

    fn lasso_box(engine: &mut Engine) {
        // A box around world (0,0)..(20,0): screen corners about the center.
        engine.set_tool(Tool::Lasso);
        primary(engine, PointerPhase::Begin, Vec2::new(390.0, 290.0));
        primary(engine, PointerPhase::Update, Vec2::new(430.0, 290.0));
        primary(engine, PointerPhase::Update, Vec2::new(430.0, 310.0));
        primary(engine, PointerPhase::Update, Vec2::new(390.0, 310.0));
        primary(engine, PointerPhase::End, Vec2::new(390.0, 310.0));
    }

    #[test]
    fn lasso_selects_then_deletes_and_undoes() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        draw_stroke(&mut engine, Vec2::new(400.0, 300.0), Vec2::new(420.0, 300.0));
        lasso_box(&mut engine);
        assert_eq!(engine.selection().len(), 1);

        engine.delete_selection();
        assert!(engine.document().scene.is_empty());
        engine.undo();
        assert_eq!(engine.document().scene.len(), 1);
    }

    #[test]
    fn lasso_move_translates_selection_and_undoes() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        draw_stroke(&mut engine, Vec2::new(400.0, 300.0), Vec2::new(420.0, 300.0));
        lasso_box(&mut engine);
        assert_eq!(engine.selection().len(), 1);

        let original_x = engine.document().scene.strokes().next().unwrap().points[0].pos.x;

        // Drag from inside the selection to the right by 20 world units.
        primary(&mut engine, PointerPhase::Begin, Vec2::new(410.0, 300.0));
        primary(&mut engine, PointerPhase::Update, Vec2::new(430.0, 300.0));
        primary(&mut engine, PointerPhase::End, Vec2::new(430.0, 300.0));

        let moved_x = engine.document().scene.strokes().next().unwrap().points[0].pos.x;
        assert!((moved_x - original_x - 20.0).abs() < 1e-3);

        engine.undo();
        let restored_x = engine.document().scene.strokes().next().unwrap().points[0].pos.x;
        assert!((restored_x - original_x).abs() < 1e-3);
    }

    #[test]
    fn hand_tool_pans_with_primary_and_does_not_draw() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        engine.set_tool(Tool::Hand);
        let start = engine.camera().position;
        primary(&mut engine, PointerPhase::Begin, Vec2::new(400.0, 300.0));
        primary(&mut engine, PointerPhase::Update, Vec2::new(460.0, 320.0));
        primary(&mut engine, PointerPhase::End, Vec2::new(460.0, 320.0));
        assert!(engine.camera().position != start);
        assert!(engine.document().scene.is_empty());
    }

    #[test]
    fn equals_detection_boxes_only_current_group() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        assert!(engine.content_boxes().is_empty());

        // A couple of strokes for the first group.
        draw_stroke(&mut engine, Vec2::new(300.0, 300.0), Vec2::new(340.0, 300.0));
        draw_stroke(&mut engine, Vec2::new(310.0, 300.0), Vec2::new(345.0, 300.0));

        // First equals sign (two bars, 100 wide, 25 apart).
        draw_stroke(&mut engine, Vec2::new(350.0, 300.0), Vec2::new(450.0, 300.0));
        draw_stroke(&mut engine, Vec2::new(350.0, 325.0), Vec2::new(450.0, 325.0));
        assert_eq!(engine.content_boxes().len(), 1);

        // A couple of strokes for the second group (same band so no line-break box fires).
        draw_stroke(&mut engine, Vec2::new(460.0, 300.0), Vec2::new(500.0, 300.0));
        draw_stroke(&mut engine, Vec2::new(470.0, 300.0), Vec2::new(505.0, 300.0));

        // Second equals sign.
        draw_stroke(&mut engine, Vec2::new(510.0, 300.0), Vec2::new(610.0, 300.0));
        draw_stroke(&mut engine, Vec2::new(510.0, 325.0), Vec2::new(610.0, 325.0));
        assert_eq!(engine.content_boxes().len(), 2);

        // The two boxes must not overlap: the second should be to the right.
        let b1 = engine.content_boxes()[0].bounds;
        let b2 = engine.content_boxes()[1].bounds;
        assert!(b2.min.x > b1.max.x - 1.0, "second box should be right of first");
    }

    #[test]
    fn equals_splits_left_and_right_into_separate_boxes() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());

        // Equals sign at screen x 400-500 → world x 0-100, split at x=50.
        // Draw content on BOTH sides before the equals fires.
        // Left-side content: screen x 300-340 → world x -100..-60, center -80 < 50.
        draw_stroke(&mut engine, Vec2::new(300.0, 300.0), Vec2::new(340.0, 300.0));
        // Right-side content: screen x 510-550 → world x 110-150, center 130 >= 50.
        draw_stroke(&mut engine, Vec2::new(510.0, 300.0), Vec2::new(550.0, 300.0));

        // Equals sign — both preceding strokes are in the group.
        draw_stroke(&mut engine, Vec2::new(400.0, 300.0), Vec2::new(500.0, 300.0));
        draw_stroke(&mut engine, Vec2::new(400.0, 325.0), Vec2::new(500.0, 325.0));

        // Left stroke → left box, right stroke → right box: 2 total.
        assert_eq!(engine.content_boxes().len(), 2, "one box per side");
        let left_box  = engine.content_boxes()[0].bounds;
        let right_box = engine.content_boxes()[1].bounds;
        // Left box should be entirely to the left of the equals sign.
        assert!(left_box.max.x < 50.0, "left box should be left of equals centre");
        // Right box should be entirely to the right of the equals sign.
        assert!(right_box.min.x > 50.0, "right box should be right of equals centre");
    }

    /// Draw a slanted content stroke followed by an equals sign, then convert the
    /// resulting (single, left-side) content box into a recognized expression
    /// labeled `latex`. Returns its world bounds.
    fn setup_recognized(engine: &mut Engine, latex: &str) -> Rect {
        // Slanted content so the box has real height; then a clean equals sign.
        draw_stroke(engine, Vec2::new(300.0, 290.0), Vec2::new(340.0, 310.0));
        draw_stroke(engine, Vec2::new(400.0, 300.0), Vec2::new(500.0, 300.0));
        draw_stroke(engine, Vec2::new(400.0, 325.0), Vec2::new(500.0, 325.0));
        let jobs = engine.take_pending_recognitions();
        assert_eq!(jobs.len(), 1, "exactly one content box for the left side");
        let job = jobs.into_iter().next().unwrap();
        let bounds = job.bounds;
        engine.apply_recognition(&job.stroke_ids(), bounds, latex.to_string(), String::new());
        assert_eq!(engine.recognized().len(), 1);
        bounds
    }

    #[test]
    fn intersecting_stroke_edits_a_recognized_expr_and_rerecognizes() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        setup_recognized(&mut engine, "x");
        let scene_before = engine.document().scene.len(); // the two equals bars

        // An intersecting stroke is just an edit *indicator*: it starts the edit
        // and is discarded (never rendered). The original handwriting is restored.
        draw_stroke(&mut engine, Vec2::new(315.0, 295.0), Vec2::new(325.0, 305.0));
        assert!(engine.recognized().is_empty(), "edit removes the typeset result");
        assert!(engine.editing_bounds().is_some(), "an edit is in progress");
        assert_eq!(
            engine.document().scene.len(),
            scene_before + 1,
            "the indicator is discarded; only the restored original remains"
        );

        // A real edit stroke right beside the box joins the set.
        draw_stroke(&mut engine, Vec2::new(342.0, 295.0), Vec2::new(350.0, 305.0));
        assert!(
            engine.take_pending_recognitions().is_empty(),
            "still accumulating — no re-recognition yet"
        );

        // A stroke far outside the box ends the edit → the set is submitted.
        draw_stroke(&mut engine, Vec2::new(700.0, 550.0), Vec2::new(710.0, 560.0));
        let jobs = engine.take_pending_recognitions();
        assert_eq!(jobs.len(), 1, "leaving the box submits the edit set");
        let job = jobs.into_iter().next().unwrap();
        assert_eq!(
            job.stroke_ids().len(),
            2,
            "original + the edit stroke, but not the indicator"
        );

        // High confidence → the strokes are replaced by the new typeset result.
        engine.apply_recognition(&job.stroke_ids(), job.bounds, "x+1".into(), String::new());
        assert_eq!(engine.recognized().len(), 1);
        assert_eq!(engine.recognized()[0].latex, "x+1");
    }

    #[test]
    fn manual_revert_restores_previous_result_and_drops_edits() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        setup_recognized(&mut engine, "x");
        let scene_before = engine.document().scene.len(); // the two equals bars

        draw_stroke(&mut engine, Vec2::new(315.0, 295.0), Vec2::new(325.0, 305.0)); // indicator
        draw_stroke(&mut engine, Vec2::new(342.0, 295.0), Vec2::new(350.0, 305.0)); // edit stroke
        assert!(engine.editing_bounds().is_some());

        engine.revert_edit_session();
        assert!(engine.editing_bounds().is_none(), "edit ended");
        assert_eq!(engine.recognized().len(), 1);
        assert_eq!(engine.recognized()[0].latex, "x", "previous result restored");
        assert_eq!(
            engine.document().scene.len(),
            scene_before,
            "all edit strokes discarded; back to just the equals bars"
        );
    }

    #[test]
    fn close_appended_stroke_begins_an_edit_without_intersecting() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        let bounds = setup_recognized(&mut engine, "x");

        // A stroke just to the right of the box (not overlapping it), in the same
        // vertical band, still starts an edit (the appended-symbol case).
        let right_screen_x = bounds.max.x + 400.0 + 4.0; // world→screen (+center.x), small gap
        draw_stroke(
            &mut engine,
            Vec2::new(right_screen_x, 295.0),
            Vec2::new(right_screen_x + 6.0, 305.0),
        );
        assert!(
            engine.recognized().is_empty(),
            "a close appended stroke begins an edit"
        );
    }

    #[test]
    fn low_confidence_edit_reverts_to_previous_result() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        setup_recognized(&mut engine, "x");

        draw_stroke(&mut engine, Vec2::new(315.0, 295.0), Vec2::new(325.0, 305.0)); // indicator
        draw_stroke(&mut engine, Vec2::new(342.0, 295.0), Vec2::new(350.0, 305.0)); // real edit stroke
        draw_stroke(&mut engine, Vec2::new(700.0, 550.0), Vec2::new(710.0, 560.0)); // ends edit
        let job = engine
            .take_pending_recognitions()
            .into_iter()
            .next()
            .expect("edit submitted");
        let scene_with_set = engine.document().scene.len();

        // Low confidence → revert: the previous typeset result comes back, the
        // restored handwriting is dropped, the user's new stroke is kept.
        engine.dismiss_recognition(job.bounds);
        assert_eq!(engine.recognized().len(), 1);
        assert_eq!(engine.recognized()[0].latex, "x", "previous result restored");
        assert_eq!(
            engine.document().scene.len(),
            scene_with_set - 1,
            "only the original handwriting stroke is removed; the new one is kept"
        );
    }

    #[test]
    fn compact_fraction_boxes_as_one_unit_on_next_line() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        // A compact fraction (small Y gaps → one line band): steep numerator,
        // long horizontal bar, steep denominator. (Steep halves so the pair
        // isn't mistaken for an equals sign.)
        draw_stroke(&mut engine, Vec2::new(398.0, 292.0), Vec2::new(402.0, 296.0));
        draw_stroke(&mut engine, Vec2::new(385.0, 300.0), Vec2::new(415.0, 300.0));
        draw_stroke(&mut engine, Vec2::new(398.0, 304.0), Vec2::new(402.0, 308.0));
        // No box yet (no line break within the compact band).
        assert!(engine.content_boxes().is_empty());

        // Go to a clearly separate new line below the fraction → the whole
        // fraction is boxed at once (the bar is inside the band, not in the gap).
        draw_stroke(&mut engine, Vec2::new(390.0, 330.0), Vec2::new(410.0, 334.0));
        assert_eq!(engine.content_boxes().len(), 1, "one box for the whole fraction");
    }

    #[test]
    fn divider_in_the_gap_reverts_the_converted_line() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        // Write a line, then a separate line below it → the first line is boxed
        // (and queued for conversion) immediately.
        draw_stroke(&mut engine, Vec2::new(398.0, 286.0), Vec2::new(402.0, 294.0)); // upper
        draw_stroke(&mut engine, Vec2::new(398.0, 326.0), Vec2::new(402.0, 334.0)); // lower
        assert_eq!(engine.content_boxes().len(), 1, "upper line boxed optimistically");

        // Drop a horizontal divider into the gap between them → revert.
        draw_stroke(&mut engine, Vec2::new(385.0, 310.0), Vec2::new(415.0, 310.0));
        assert!(engine.content_boxes().is_empty(), "divider reverts the box");
    }

    #[test]
    fn two_unrelated_strokes_do_not_trigger_equals() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        // A horizontal bar then a steep diagonal on roughly the same Y band
        // (so line detection doesn't fire either) — not an equals sign.
        draw_stroke(&mut engine, Vec2::new(350.0, 300.0), Vec2::new(450.0, 300.0));
        draw_stroke(&mut engine, Vec2::new(350.0, 300.0), Vec2::new(450.0, 370.0));
        assert!(engine.content_boxes().is_empty());
    }

    #[test]
    fn middle_button_pans_without_drawing() {
        let mut engine = Engine::new();
        engine.set_viewport(vp());
        let start = engine.camera().position;
        engine.handle_input(InputEvent::pointer(
            PointerDevice::Mouse,
            PointerButton::Middle,
            PointerPhase::Begin,
            Vec2::new(400.0, 300.0),
            1.0,
        ));
        engine.handle_input(InputEvent::pointer(
            PointerDevice::Mouse,
            PointerButton::Middle,
            PointerPhase::Update,
            Vec2::new(450.0, 300.0),
            1.0,
        ));
        engine.handle_input(InputEvent::pointer(
            PointerDevice::Mouse,
            PointerButton::Middle,
            PointerPhase::End,
            Vec2::new(450.0, 300.0),
            1.0,
        ));
        assert!(engine.camera().position != start);
        assert!(engine.document().scene.is_empty());
    }
}
