//! The egui application: a thin client over [`whiteboard_document::Engine`].
//!
//! Responsibilities are deliberately limited to:
//! 1. Translating egui input into engine [`InputEvent`]s.
//! 2. Driving the engine's command surface from toolbar buttons.
//! 3. Painting the renderer's screen-space output.
//!
//! No stroke/camera/undo logic lives here.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Instant;

use eframe::egui;

use whiteboard_core::color::Color;
use whiteboard_core::geometry::{Rect, Vec2, Viewport};
use whiteboard_core::ids::NodeId;
use whiteboard_core::input::{InputEvent, PointerButton, PointerDevice, PointerPhase};
use whiteboard_core::tool::Tool;
use whiteboard_document::engine::HANDLE_SCREEN_SIZE;
use whiteboard_document::Engine;
use whiteboard_ml::mathpix::MathpixCredentials;
use whiteboard_renderer as renderer;

/// Default file the Save/Load buttons read and write.
const DOCUMENT_FILE: &str = "whiteboard_document.json";

/// Recognitions below this confidence (0..1) are discarded, not converted.
const MIN_RECOGNITION_CONFIDENCE: f32 = 0.5;

/// A finished Mathpix recognition, sent from a worker thread back to the UI.
struct RecogMsg {
    stroke_ids: Vec<NodeId>,
    bounds: Rect,
    /// `(latex, svg, confidence)` on success; `svg` empty if none was returned,
    /// `confidence` is 1.0 when Mathpix didn't report one.
    result: Result<(String, String, f32), String>,
}

/// Cached render of one recognized expression. The parsed SVG `tree` is the
/// resolution-independent source of truth (built once when the LaTeX appears or
/// changes); `tex` is a rasterization of it at `tex_px_h` pixels tall, refreshed
/// only when the on-screen size changes (i.e. on zoom, never on pan/redraw).
struct MathRender {
    tree: resvg::usvg::Tree,
    /// Width / height of the SVG.
    aspect: f32,
    tex: Option<egui::TextureHandle>,
    tex_px_h: u32,
}

/// The application state held across frames.
pub struct WhiteboardApp {
    engine: Engine,
    /// Path used by Save/Load.
    document_path: PathBuf,
    /// Transient status message shown in the toolbar.
    status: String,
    /// Mathpix credentials loaded from the environment, if present.
    mathpix: Option<MathpixCredentials>,
    /// Channel worker threads use to return recognition results.
    recog_tx: Sender<RecogMsg>,
    recog_rx: Receiver<RecogMsg>,
    /// Number of recognition requests currently in flight (for repaint/status).
    recog_in_flight: usize,
    /// Rendered-math cache, keyed by LaTeX source. Entries are rebuilt only when
    /// the source changes and pruned when their expression disappears.
    math_cache: HashMap<String, MathRender>,
    /// Monotonic clock origin, used to feed [`Engine::tick`].
    start: Instant,
}

impl WhiteboardApp {
    /// Construct the app with a fresh, empty document.
    pub fn new() -> Self {
        let (recog_tx, recog_rx) = std::sync::mpsc::channel();
        let mathpix = MathpixCredentials::from_env();
        let status = if mathpix.is_none() {
            "Mathpix disabled — set MATHPIX_APP_ID and MATHPIX_APP_KEY to enable recognition".to_string()
        } else {
            String::new()
        };
        Self {
            engine: Engine::new(),
            document_path: PathBuf::from(DOCUMENT_FILE),
            status,
            mathpix,
            recog_tx,
            recog_rx,
            recog_in_flight: 0,
            math_cache: HashMap::new(),
            start: Instant::now(),
        }
    }
}

impl Default for WhiteboardApp {
    fn default() -> Self {
        Self::new()
    }
}

impl eframe::App for WhiteboardApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.keyboard_shortcuts(ctx);
        self.toolbar(ctx);
        // Advance time-based deferrals (the line-break grace window).
        self.engine.tick(self.start.elapsed().as_secs_f64());
        if self.engine.has_pending_line_boxes() {
            // Keep ticking so a deferred box resolves even without further input.
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        self.pump_recognition(ctx);
        self.sync_math_cache(ctx);
        self.canvas(ctx);
    }
}

impl WhiteboardApp {
    /// Keyboard shortcuts: Ctrl+Z / Ctrl+Y (or Ctrl+Shift+Z) for undo/redo.
    fn keyboard_shortcuts(&mut self, ctx: &egui::Context) {
        ctx.input_mut(|i| {
            let undo = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Z);
            let redo = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Y);
            let redo_alt = egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                egui::Key::Z,
            );
            if i.consume_shortcut(&undo) {
                self.engine.undo();
            }
            if i.consume_shortcut(&redo) || i.consume_shortcut(&redo_alt) {
                self.engine.redo();
            }
        });

        // Single-key shortcuts (no modifiers).
        // E is an action (insert `=`), not a tool switch, so it's handled separately.
        let (tool, insert_equals) = ctx.input(|i| {
            if i.modifiers.any() {
                return (None, false);
            }
            let tool = if i.key_pressed(egui::Key::P) {
                Some(Tool::Pen)
            } else if i.key_pressed(egui::Key::S) {
                Some(Tool::Eraser)
            } else if i.key_pressed(egui::Key::A) {
                Some(Tool::AreaEraser)
            } else if i.key_pressed(egui::Key::L) {
                Some(Tool::Lasso)
            } else if i.key_pressed(egui::Key::H) {
                Some(Tool::Hand)
            } else {
                None
            };
            let insert_equals = i.key_pressed(egui::Key::E);
            (tool, insert_equals)
        });
        if let Some(tool) = tool {
            self.engine.set_tool(tool);
        }
        if insert_equals {
            self.engine.insert_equals_at_cursor();
        }

        // Delete / Backspace removes the current lasso selection.
        let delete = ctx.input(|i| {
            i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace)
        });
        if delete {
            self.engine.delete_selection();
        }
    }

    /// Top toolbar with all Phase-1 actions and the pen style controls.
    fn toolbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled_ui(self.engine.can_undo(), |ui| {
                    if ui.button("⟲ Undo").clicked() {
                        self.engine.undo();
                    }
                });
                ui.add_enabled_ui(self.engine.can_redo(), |ui| {
                    if ui.button("⟳ Redo").clicked() {
                        self.engine.redo();
                    }
                });
                if ui.button("🗑 Clear").clicked() {
                    self.engine.clear();
                }

                ui.separator();

                if ui.button("💾 Save").clicked() {
                    self.save_document();
                }
                if ui.button("📂 Load").clicked() {
                    self.load_document();
                }

                ui.separator();

                // Tool / mode selector.
                ui.label("Tool:");
                for (name, tool) in [
                    ("✏ Pen (P)", Tool::Pen),
                    ("🩹 Eraser (S)", Tool::Eraser),
                    ("🧽 Area Eraser (A)", Tool::AreaEraser),
                    ("⬚ Lasso (L)", Tool::Lasso),
                    ("🖐 Hand (H)", Tool::Hand),
                ] {
                    let selected = self.engine.tool() == tool;
                    if ui.selectable_label(selected, name).clicked() {
                        self.engine.set_tool(tool);
                    }
                }

                ui.separator();

                // Pen color swatches (only meaningful for the pen).
                ui.add_enabled_ui(self.engine.tool() == Tool::Pen, |ui| {
                    ui.label("Color:");
                for (name, color) in [
                    ("Black", Color::BLACK),
                    ("Blue", Color::BLUE),
                    ("Red", Color::RED),
                    ("Green", Color::GREEN),
                ] {
                    let selected = self.engine.style().color == color;
                    if ui
                        .selectable_label(selected, name)
                        .clicked()
                    {
                        self.engine.style_mut().color = color;
                    }
                }

                ui.separator();

                    // Pen width.
                    ui.label("Width:");
                    let mut width = self.engine.style().width;
                    if ui
                        .add(egui::Slider::new(&mut width, 1.0..=24.0).step_by(0.5))
                        .changed()
                    {
                        self.engine.style_mut().width = width;
                    }
                });

                ui.separator();

                // Zoom readout + reset.
                let zoom = self.engine.camera().zoom;
                ui.label(format!("Zoom: {:.0}%", zoom * 100.0));
                if ui.button("Reset view").clicked() {
                    self.engine.camera_mut().reset();
                }
            });

            if !self.status.is_empty() {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(&self.status).weak());
                });
            }
        });
    }

    /// The infinite-canvas drawing surface.
    fn canvas(&mut self, ctx: &egui::Context) {
        let canvas_frame = egui::Frame::none().fill(egui::Color32::WHITE);
        egui::CentralPanel::default()
            .frame(canvas_frame)
            .show(ctx, |ui| {
                let size = ui.available_size();
                let (response, painter) =
                    ui.allocate_painter(size, egui::Sense::click_and_drag());
                let rect = response.rect;
                let origin = rect.min; // screen position of canvas-local (0,0)

                // Tell the engine this frame's surface size.
                self.engine
                    .set_viewport(Viewport::new(rect.width(), rect.height()));

                // Translate egui input into device-neutral engine events.
                // A press only *starts* a canvas interaction when the pointer is
                // over the canvas, so clicking toolbar widgets can't begin a
                // stroke/pan; an in-progress drag still finishes if it strays.
                self.forward_input(ctx, origin, response.contains_pointer());

                // Draw: background, grid, committed strokes, in-progress stroke.
                painter.rect_filled(rect, 0.0, egui::Color32::WHITE);
                self.draw_grid(&painter, origin);
                self.draw_strokes(&painter, origin);
                self.draw_equals_content_box(&painter, origin);
                self.draw_recognized(&painter, origin);
                self.draw_selection_overlay(&painter, origin);
                self.draw_tool_cursor(ctx, &response, &painter);

                // Keep animating while interacting or scrolling.
                if response.dragged() || response.hovered() {
                    ctx.request_repaint();
                }
            });
    }

    /// Dispatch any newly finalized content boxes to Mathpix on worker threads,
    /// then apply any results that have come back. Keeps the network call off the
    /// UI thread so drawing stays smooth.
    fn pump_recognition(&mut self, ctx: &egui::Context) {
        // Dispatch pending jobs (only if credentials are configured).
        let jobs = self.engine.take_pending_recognitions();
        if !jobs.is_empty() {
            if let Some(creds) = self.mathpix.clone() {
                for job in jobs {
                    let tx = self.recog_tx.clone();
                    let creds = creds.clone();
                    let ctx = ctx.clone();
                    let stroke_ids = job.stroke_ids();
                    let bounds = job.bounds;
                    let strokes = job.strokes;
                    self.recog_in_flight += 1;
                    std::thread::spawn(move || {
                        let result = whiteboard_ml::mathpix::recognize_strokes(&strokes, &creds)
                            .map(|r| (r.latex, r.svg.unwrap_or_default(), r.confidence.unwrap_or(1.0)))
                            .map_err(|e| e.to_string());
                        let _ = tx.send(RecogMsg {
                            stroke_ids,
                            bounds,
                            result,
                        });
                        ctx.request_repaint(); // wake the UI when the result lands
                    });
                }
            }
            // If no credentials, jobs are simply dropped (boxes stay un-recognized).
        }

        // Apply any results that have arrived.
        while let Ok(msg) = self.recog_rx.try_recv() {
            self.recog_in_flight = self.recog_in_flight.saturating_sub(1);
            match msg.result {
                Ok((latex, svg, confidence)) => {
                    if confidence < MIN_RECOGNITION_CONFIDENCE {
                        // Too uncertain — drop the box, keep the handwriting.
                        self.engine.dismiss_recognition(msg.bounds);
                        self.status = format!("Low confidence ({:.0}%) — left as is", confidence * 100.0);
                    } else {
                        self.engine
                            .apply_recognition(&msg.stroke_ids, msg.bounds, latex, svg);
                    }
                }
                Err(e) => {
                    self.status = format!("Recognition failed: {e}");
                }
            }
        }

        if self.recog_in_flight > 0 {
            ctx.request_repaint();
        }
    }

    /// Map this frame's egui pointer/scroll state to [`InputEvent`]s.
    ///
    /// `over_canvas` gates *starting* an interaction (and zoom), so presses on
    /// toolbar widgets don't leak into the canvas. Update/End are always
    /// forwarded so a drag that began on the canvas finalizes cleanly.
    fn forward_input(&mut self, ctx: &egui::Context, origin: egui::Pos2, over_canvas: bool) {
        let mut events: Vec<InputEvent> = Vec::new();

        ctx.input(|i| {
            // Fall back to the last known position so a release outside the
            // surface still ends the stroke cleanly.
            let pos = i
                .pointer
                .interact_pos()
                .or_else(|| i.pointer.latest_pos());
            let Some(pos) = pos else {
                return;
            };
            let local = Vec2::new(pos.x - origin.x, pos.y - origin.y);

            // Primary (left) button → drawing/erasing/hand-pan.
            push_button_events(
                &mut events,
                i,
                egui::PointerButton::Primary,
                PointerButton::Primary,
                local,
                over_canvas,
            );
            // Middle button → panning.
            push_button_events(
                &mut events,
                i,
                egui::PointerButton::Middle,
                PointerButton::Middle,
                local,
                over_canvas,
            );

            // Ctrl+wheel → zoom; plain wheel → pan vertically.
            let scroll = i.raw_scroll_delta.y;
            if scroll != 0.0 && over_canvas {
                if i.modifiers.ctrl || i.modifiers.mac_cmd {
                    events.push(InputEvent::Scroll {
                        delta: scroll,
                        position: local,
                    });
                }
                // Plain scroll is handled after the closure (needs &mut engine).
            }
        });

        for event in events {
            self.engine.handle_input(event);
        }

        // Plain scroll → vertical pan (outside the closure so we can borrow engine).
        let (scroll, ctrl, over) = ctx.input(|i| {
            (
                i.raw_scroll_delta.y,
                i.modifiers.ctrl || i.modifiers.mac_cmd,
                over_canvas,
            )
        });
        if scroll != 0.0 && over && !ctrl {
            self.engine
                .camera_mut()
                .pan_by_screen(Vec2::new(0.0, scroll * 3.0));
        }
    }

    /// Set the mouse cursor and draw a tool-specific overlay (the eraser ring).
    fn draw_tool_cursor(
        &self,
        ctx: &egui::Context,
        response: &egui::Response,
        painter: &egui::Painter,
    ) {
        match self.engine.tool() {
            Tool::Pen | Tool::Lasso => ctx.set_cursor_icon(egui::CursorIcon::Crosshair),
            Tool::Hand => {
                // Closed fist while dragging, open hand otherwise.
                ctx.set_cursor_icon(if response.dragged() {
                    egui::CursorIcon::Grabbing
                } else {
                    egui::CursorIcon::Grab
                });
            }
            Tool::Eraser | Tool::AreaEraser => {
                ctx.set_cursor_icon(egui::CursorIcon::None);
                if let Some(pos) = response.hover_pos() {
                    // Ring sized to match the engine's eraser radius on screen.
                    let radius = self.engine.eraser_world_radius() * self.engine.camera().zoom;
                    painter.circle_stroke(
                        pos,
                        radius,
                        egui::Stroke::new(1.5, egui::Color32::from_rgb(120, 120, 130)),
                    );
                }
            }
        }
    }

    /// Draw one box per detected equals sign, each enclosing only the strokes
    /// written since the previous `=` (or session start). Boxes accumulate as
    /// the user keeps writing expressions.
    fn draw_equals_content_box(&self, painter: &egui::Painter, origin: egui::Pos2) {
        let camera = self.engine.camera();
        let viewport = self.engine.viewport();
        let color = egui::Color32::from_rgb(30, 140, 200);
        let fill = egui::Color32::from_rgba_unmultiplied(30, 140, 200, 18);
        for cb in self.engine.content_boxes() {
            let min = to_pos(camera.world_to_screen(cb.bounds.min, viewport), origin);
            let max = to_pos(camera.world_to_screen(cb.bounds.max, viewport), origin);
            painter.rect(
                egui::Rect::from_two_pos(min, max),
                0.0,
                fill,
                egui::Stroke::new(1.5, color),
            );
        }
    }

    /// Draw recognized expressions: blit each one's cached, typeset-math texture
    /// (built by [`Self::sync_math_cache`]) into its box, aspect-preserved. Falls
    /// back to showing the LaTeX source if no render is available yet.
    fn draw_recognized(&self, painter: &egui::Painter, origin: egui::Pos2) {
        let camera = self.engine.camera();
        let viewport = self.engine.viewport();
        for r in self.engine.recognized() {
            let min = to_pos(camera.world_to_screen(r.bounds.min, viewport), origin);
            let max = to_pos(camera.world_to_screen(r.bounds.max, viewport), origin);
            let box_rect = egui::Rect::from_two_pos(min, max);

            if let Some(tex) = self.math_cache.get(&r.latex).and_then(|m| m.tex.as_ref()) {
                let aspect = self.math_cache[&r.latex].aspect;
                let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                painter.image(tex.id(), contain(box_rect, aspect), uv, egui::Color32::WHITE);
                continue;
            }

            // Fallback: source text until a render exists.
            let font_size = (r.bounds.height() * camera.zoom * 0.6).clamp(10.0, 40.0);
            painter.text(
                box_rect.center(),
                egui::Align2::CENTER_CENTER,
                &r.latex,
                egui::FontId::monospace(font_size),
                egui::Color32::from_rgb(20, 60, 30),
            );
        }
    }

    /// Rebuild the rendered-math cache for the current recognitions.
    ///
    /// Per expression: parse its SVG into a vector tree **once** (on first sight
    /// or when the LaTeX source changes), then rasterize that tree to a texture
    /// only when its on-screen pixel height changes — i.e. on zoom, never during
    /// panning or ordinary redraws. The LaTeX→SVG step already happened once, at
    /// recognition time.
    fn sync_math_cache(&mut self, ctx: &egui::Context) {
        // Drop cache entries whose expression no longer exists (invalidation).
        let live: std::collections::HashSet<String> =
            self.engine.recognized().iter().map(|r| r.latex.clone()).collect();
        self.math_cache.retain(|k, _| live.contains(k));

        let zoom = self.engine.camera().zoom;
        let ppp = ctx.pixels_per_point();

        // Snapshot so the engine borrow is released before mutating the cache.
        let items: Vec<(String, String, f32, f32)> = self
            .engine
            .recognized()
            .iter()
            .filter(|r| !r.svg.is_empty())
            .map(|r| (r.latex.clone(), r.svg.clone(), r.bounds.width(), r.bounds.height()))
            .collect();

        for (latex, svg, w, h) in items {
            // Parse the SVG into a resolution-independent tree once per source.
            if !self.math_cache.contains_key(&latex) {
                let opt = resvg::usvg::Options::default();
                let Ok(tree) = resvg::usvg::Tree::from_str(&svg, &opt) else {
                    continue;
                };
                let size = tree.size();
                let aspect = if size.height() > 0.0 {
                    size.width() / size.height()
                } else {
                    1.0
                };
                self.math_cache.insert(
                    latex.clone(),
                    MathRender { tree, aspect, tex: None, tex_px_h: 0 },
                );
            }
            let entry = self.math_cache.get_mut(&latex).unwrap();

            // On-screen drawn height in device pixels, aspect-fit into the box.
            let mut draw_h = h * zoom;
            if draw_h * entry.aspect > w * zoom {
                draw_h = (w * zoom) / entry.aspect;
            }
            let target = (draw_h * ppp).round().clamp(8.0, 2048.0) as u32;

            // Re-rasterize only when the target size actually changed.
            if entry.tex.is_none() || entry.tex_px_h != target {
                if let Some(tex) = rasterize_svg(ctx, &entry.tree, target) {
                    entry.tex = Some(tex);
                    entry.tex_px_h = target;
                }
            }
        }
    }

    /// Draw the in-progress lasso outline and the current selection's highlight,
    /// bounding box, and corner resize handles.
    fn draw_selection_overlay(&self, painter: &egui::Painter, origin: egui::Pos2) {
        let camera = self.engine.camera();
        let viewport = self.engine.viewport();
        let accent = egui::Color32::from_rgb(40, 120, 240);

        // In-progress lasso outline (closed for preview).
        if let Some(path) = self.engine.lasso_path() {
            if path.len() >= 2 {
                let mut pts: Vec<egui::Pos2> = path
                    .iter()
                    .map(|w| to_pos(camera.world_to_screen(*w, viewport), origin))
                    .collect();
                pts.push(pts[0]);
                painter.add(egui::Shape::line(pts, egui::Stroke::new(1.5, accent)));
            }
        }

        // Existing selection.
        if let Some(bounds) = self.engine.selection_bounds() {
            let selection = self.engine.selection();
            let highlight = egui::Color32::from_rgba_unmultiplied(40, 120, 240, 70);
            for stroke in self.engine.document().scene.strokes() {
                if selection.contains(&stroke.id) {
                    let rs = renderer::render_stroke(stroke, camera, viewport);
                    if rs.points.len() >= 2 {
                        let pts: Vec<egui::Pos2> =
                            rs.points.iter().map(|p| to_pos(*p, origin)).collect();
                        painter.add(egui::Shape::line(
                            pts,
                            egui::Stroke::new(rs.width + 6.0, highlight),
                        ));
                    }
                }
            }

            // Bounding box + corner handles.
            let min = to_pos(camera.world_to_screen(bounds.min, viewport), origin);
            let max = to_pos(camera.world_to_screen(bounds.max, viewport), origin);
            let rect = egui::Rect::from_two_pos(min, max);
            painter.rect(
                rect,
                0.0,
                egui::Color32::from_rgba_unmultiplied(40, 120, 240, 18),
                egui::Stroke::new(1.0, accent),
            );
            for corner in [
                rect.left_top(),
                rect.right_top(),
                rect.right_bottom(),
                rect.left_bottom(),
            ] {
                let handle = egui::Rect::from_center_size(
                    corner,
                    egui::vec2(HANDLE_SCREEN_SIZE, HANDLE_SCREEN_SIZE),
                );
                painter.rect(handle, 0.0, egui::Color32::WHITE, egui::Stroke::new(1.0, accent));
            }
        }
    }

    fn draw_grid(&self, painter: &egui::Painter, origin: egui::Pos2) {
        let grid_color = egui::Color32::from_rgb(232, 235, 240);
        let stroke = egui::Stroke::new(1.0, grid_color);
        for line in renderer::build_grid(
            self.engine.camera(),
            self.engine.viewport(),
            64.0,
        ) {
            painter.line_segment(
                [to_pos(line.from, origin), to_pos(line.to, origin)],
                stroke,
            );
        }
    }

    fn draw_strokes(&self, painter: &egui::Painter, origin: egui::Pos2) {
        let camera = self.engine.camera();
        let viewport = self.engine.viewport();

        // Committed strokes (culled to the viewport). While the partial eraser
        // is dragging, affected strokes are previewed already cut.
        let frame = renderer::build_scene_frame_erasing(
            &self.engine.document().scene,
            camera,
            viewport,
            self.engine.partial_eraser(),
        );
        for rs in &frame {
            draw_render_stroke(painter, rs, origin);
        }

        // Live, in-progress stroke (not yet committed to the scene).
        if let Some(stroke) = self.engine.in_progress_stroke() {
            let rs = renderer::render_stroke(stroke, camera, viewport);
            draw_render_stroke(painter, &rs, origin);
        }
    }

    fn save_document(&mut self) {
        match self.engine.to_json() {
            Ok(json) => match std::fs::write(&self.document_path, json) {
                Ok(()) => {
                    self.status = format!("Saved to {}", self.document_path.display());
                }
                Err(e) => self.status = format!("Save failed: {e}"),
            },
            Err(e) => self.status = format!("Save failed: {e}"),
        }
    }

    fn load_document(&mut self) {
        match std::fs::read_to_string(&self.document_path) {
            Ok(json) => match self.engine.load_json(&json) {
                Ok(()) => {
                    self.status = format!("Loaded {}", self.document_path.display());
                }
                Err(e) => self.status = format!("Load failed: {e}"),
            },
            Err(e) => self.status = format!("Load failed: {e}"),
        }
    }
}

/// Emit Begin/Update/End events for one egui button as a neutral engine button.
///
/// `allow_begin` suppresses the Begin phase when the press did not land on the
/// canvas, preventing toolbar clicks from starting a canvas interaction.
fn push_button_events(
    events: &mut Vec<InputEvent>,
    input: &egui::InputState,
    egui_button: egui::PointerButton,
    button: PointerButton,
    local: Vec2,
    allow_begin: bool,
) {
    if allow_begin && input.pointer.button_pressed(egui_button) {
        events.push(InputEvent::pointer(
            PointerDevice::Mouse,
            button,
            PointerPhase::Begin,
            local,
            1.0,
        ));
    }
    if input.pointer.button_down(egui_button) {
        events.push(InputEvent::pointer(
            PointerDevice::Mouse,
            button,
            PointerPhase::Update,
            local,
            1.0,
        ));
    }
    if input.pointer.button_released(egui_button) {
        events.push(InputEvent::pointer(
            PointerDevice::Mouse,
            button,
            PointerPhase::End,
            local,
            1.0,
        ));
    }
}

/// Convert a screen-local engine point to an absolute egui position.
#[inline]
fn to_pos(v: Vec2, origin: egui::Pos2) -> egui::Pos2 {
    egui::pos2(v.x + origin.x, v.y + origin.y)
}

/// The largest rect of the given `aspect` (w/h) that fits inside `rect`, centered.
fn contain(rect: egui::Rect, aspect: f32) -> egui::Rect {
    let (bw, bh) = (rect.width(), rect.height());
    let mut w = bh * aspect;
    let mut h = bh;
    if w > bw {
        w = bw;
        h = bw / aspect.max(1e-3);
    }
    egui::Rect::from_center_size(rect.center(), egui::vec2(w, h))
}

/// Rasterize a cached SVG `tree` to a `target_h`-pixel-tall egui texture.
/// Returns `None` if the tree has no area or a pixmap can't be allocated.
fn rasterize_svg(
    ctx: &egui::Context,
    tree: &resvg::usvg::Tree,
    target_h: u32,
) -> Option<egui::TextureHandle> {
    let size = tree.size();
    if size.height() <= 0.0 {
        return None;
    }
    let scale = target_h as f32 / size.height();
    let w = (size.width() * scale).ceil().max(1.0) as u32;
    let h = (size.height() * scale).ceil().max(1.0) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h)?;
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(tree, transform, &mut pixmap.as_mut());

    // tiny-skia pixels are premultiplied RGBA, matching Color32's expectation.
    let pixels: Vec<egui::Color32> = pixmap
        .pixels()
        .iter()
        .map(|p| egui::Color32::from_rgba_premultiplied(p.red(), p.green(), p.blue(), p.alpha()))
        .collect();
    let image = egui::ColorImage {
        size: [w as usize, h as usize],
        pixels,
    };
    Some(ctx.load_texture("math", image, egui::TextureOptions::LINEAR))
}

/// Convert a backend-neutral color to egui's color type.
#[inline]
fn to_color32(c: Color) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(c.r, c.g, c.b, c.a)
}

/// Draw a single prepared stroke with rounded joins/caps.
fn draw_render_stroke(painter: &egui::Painter, rs: &renderer::RenderStroke, origin: egui::Pos2) {
    let color = to_color32(rs.color);
    match rs.points.len() {
        0 => {}
        // A single sample renders as a filled dot (a tap/click).
        1 => {
            painter.circle_filled(to_pos(rs.points[0], origin), rs.width * 0.5, color);
        }
        _ => {
            let points: Vec<egui::Pos2> =
                rs.points.iter().map(|p| to_pos(*p, origin)).collect();
            let first = points[0];
            let last = points[points.len() - 1];
            painter.add(egui::Shape::line(
                points,
                egui::Stroke::new(rs.width, color),
            ));
            // Round the end caps so strokes don't look flat / squared off.
            let r = rs.width * 0.5;
            painter.circle_filled(first, r, color);
            painter.circle_filled(last, r, color);
        }
    }
}
