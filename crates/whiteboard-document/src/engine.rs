//! The [`Engine`]: the GUI-independent heart of the application.
//!
//! It owns the document, the camera, the undo/redo history and the active-tool
//! state, and exposes a small command surface plus a single
//! [`handle_input`](Engine::handle_input) entry point. Frontends translate
//! platform events into [`InputEvent`]s, forward them here, and render the
//! resulting state — keeping all interaction logic out of the UI layer.

use whiteboard_core::camera::Camera;
use whiteboard_core::geometry::{Rect, Vec2, Viewport};
use whiteboard_core::history::History;
use whiteboard_core::ids::NodeId;
use whiteboard_core::input::{InputEvent, PointerButton, PointerEvent, PointerPhase};
use whiteboard_core::stroke::{Stroke, StrokePoint, StrokeStyle};
use whiteboard_core::tool::Tool;
use whiteboard_ml::{detect_equals_pair, is_new_line, ContentBox, EqualsConfig, LineConfig};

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

/// Eraser hit radius in **screen pixels**; converted to world units per zoom so
/// the eraser feels the same size at every zoom level.
pub const ERASER_SCREEN_RADIUS: f32 = 12.0;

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

/// Seconds a line-break content box is held back before being committed, so the
/// writer can fill content between the lines and cancel a false line break.
pub const LINE_BOX_DELAY_SECS: f64 = 3.0;

/// A line-break content box awaiting confirmation. If, once
/// [`LINE_BOX_DELAY_SECS`] elapses, any stroke sits vertically in the gap
/// between the two lines, the box is dropped instead of created.
#[derive(Clone, Debug)]
struct PendingLineBox {
    bounds: Rect,
    strokes: Vec<Stroke>,
    /// Vertical gap (world Y) to watch: completed line's bottom..new line's top.
    gap_lo: f32,
    gap_hi: f32,
    /// Monotonic deadline (seconds); set lazily on the first poll.
    deadline: Option<f64>,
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
    /// Line-break boxes held back pending the [`LINE_BOX_DELAY_SECS`] grace
    /// window (see [`PendingLineBox`]).
    pending_line_boxes: Vec<PendingLineBox>,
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
            pending_line_boxes: Vec::new(),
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
        ERASER_SCREEN_RADIUS / self.camera.zoom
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

        // Vertical midpoint of the equals sign used as the left/right divider.
        let split_x = (eq_match.bounds.min.x + eq_match.bounds.max.x) * 0.5;

        let group_end = n - 2;
        let boxes_start = self.content_boxes.len();
        if group_end > self.group_start {
            let mut left: Option<Rect> = None;
            let mut right: Option<Rect> = None;
            let mut left_strokes: Vec<Stroke> = Vec::new();
            let mut right_strokes: Vec<Stroke> = Vec::new();

            for s in &strokes[self.group_start..group_end] {
                if let Some(b) = s.bounds() {
                    let center_x = (b.min.x + b.max.x) * 0.5;
                    let (acc, bucket) = if center_x < split_x {
                        (&mut left, &mut left_strokes)
                    } else {
                        (&mut right, &mut right_strokes)
                    };
                    *acc = Some(match *acc {
                        Some(prev) => Rect {
                            min: prev.min.min(b.min),
                            max: prev.max.max(b.max),
                        },
                        None => b,
                    });
                    bucket.push((*s).clone());
                }
            }

            if let Some(bounds) = left {
                self.push_content_box(bounds, left_strokes);
            }
            if let Some(bounds) = right {
                self.push_content_box(bounds, right_strokes);
            }
        }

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
        let mut removed = 0usize;
        for &id in stroke_ids {
            if self.document.scene.remove_node(id).is_some() {
                removed += 1;
            }
        }

        // Drop the content box that framed these strokes (matched by bounds).
        if let Some(pos) = self.content_boxes.iter().position(|c| c.bounds == bounds) {
            self.content_boxes.remove(pos);
        }

        // Removed strokes all preceded the current group/line cursors, so shift
        // those indices down by however many were actually removed.
        self.group_start = self.group_start.saturating_sub(removed);
        self.line_start = self.line_start.saturating_sub(removed);

        if !latex.is_empty() {
            self.recognized.push(RecognizedExpr {
                bounds,
                latex,
                svg,
            });
        }
    }

    /// Dismiss a recognition without converting: remove the content box framing
    /// the strokes but leave the handwriting untouched. Used when recognition
    /// confidence is too low to trust.
    pub fn dismiss_recognition(&mut self, bounds: Rect) {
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
        let matched = self.detect_equals_on_commit();
        if matched {
            let n = self.document.scene.strokes().count();
            self.line_start = n;
            self.current_line_y = None;
        } else {
            // Check if this stroke lands between the most recent equals bars.
            // If so, the user is writing inside the `=` (e.g. ≠ scratch-out),
            // so revoke the boxes that equals detection just pushed.
            self.maybe_revoke_equals_boxes();
            self.check_line_on_commit();
        }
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
    /// against the running current-line Y band. When a significant downward
    /// gap is detected, boxes the completed line's strokes and starts a new band.
    fn check_line_on_commit(&mut self) {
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
                // Seal the previous line — box strokes from line_start..n-1.
                if n - 1 > self.line_start {
                    let mut bounds: Option<Rect> = None;
                    let mut line_strokes: Vec<Stroke> = Vec::new();
                    for s in &strokes[self.line_start..n - 1] {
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
                    if let Some(bounds) = bounds {
                        // Defer the box: the writer might still fill content
                        // *between* the two lines (e.g. a fraction), which would
                        // make this a false line break. The vertical gap to watch
                        // is between the completed line's bottom and the new
                        // line's top.
                        self.pending_line_boxes.push(PendingLineBox {
                            bounds,
                            strokes: line_strokes,
                            gap_lo: line_y_max,
                            gap_hi: lb.min.y,
                            deadline: None,
                        });
                    }
                }
                self.line_start = n - 1;
                // Advance group_start too so the next equals content box
                // only covers strokes since this line break, not before it.
                self.group_start = self.line_start;
                self.current_line_y = Some((lb.min.y, lb.max.y));
            } else {
                // Extend the current line's Y band.
                self.current_line_y =
                    Some((line_y_min.min(lb.min.y), line_y_max.max(lb.max.y)));
            }
        } else {
            self.current_line_y = Some((lb.min.y, lb.max.y));
        }
    }

    /// Advance time-based deferrals. Frontends call this each frame with a
    /// monotonic clock in seconds (e.g. seconds since app start).
    ///
    /// For each deferred line-break box whose grace window has elapsed, the box
    /// is created only if no stroke now occupies the vertical gap between the two
    /// lines; otherwise it's dropped (the line break was a false positive — the
    /// writer filled the space between, e.g. with a fraction).
    pub fn tick(&mut self, now_secs: f64) {
        if self.pending_line_boxes.is_empty() {
            return;
        }
        // Start the clock on first sighting.
        for p in &mut self.pending_line_boxes {
            if p.deadline.is_none() {
                p.deadline = Some(now_secs + LINE_BOX_DELAY_SECS);
            }
        }
        let mut i = 0;
        while i < self.pending_line_boxes.len() {
            if self.pending_line_boxes[i]
                .deadline
                .is_some_and(|d| now_secs >= d)
            {
                let p = self.pending_line_boxes.remove(i);
                let occupied = self.document.scene.strokes().any(|s| {
                    s.bounds().is_some_and(|b| {
                        let cy = (b.min.y + b.max.y) * 0.5;
                        cy > p.gap_lo && cy < p.gap_hi
                    })
                });
                if !occupied {
                    self.push_content_box(p.bounds, p.strokes);
                }
                // else: false line break — drop the box and its strokes.
            } else {
                i += 1;
            }
        }
    }

    /// Whether any deferred line-break boxes are still pending. Frontends use it
    /// to keep requesting repaints so [`Engine::tick`] runs until they resolve.
    pub fn has_pending_line_boxes(&self) -> bool {
        !self.pending_line_boxes.is_empty()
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
        self.pending_line_boxes.clear();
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
        self.pending_line_boxes.clear();
        Ok(())
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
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
