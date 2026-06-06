//! The egui application: a thin client over [`whiteboard_document::Engine`].
//!
//! Responsibilities are deliberately limited to:
//! 1. Translating egui input into engine [`InputEvent`]s.
//! 2. Driving the engine's command surface from toolbar buttons.
//! 3. Painting the renderer's screen-space output.
//!
//! No stroke/camera/undo logic lives here.

use std::path::PathBuf;

use eframe::egui;

use whiteboard_core::color::Color;
use whiteboard_core::geometry::{Vec2, Viewport};
use whiteboard_core::input::{InputEvent, PointerButton, PointerDevice, PointerPhase};
use whiteboard_core::tool::Tool;
use whiteboard_document::engine::HANDLE_SCREEN_SIZE;
use whiteboard_document::Engine;
use whiteboard_renderer as renderer;

/// Default file the Save/Load buttons read and write.
const DOCUMENT_FILE: &str = "whiteboard_document.json";

/// The application state held across frames.
pub struct WhiteboardApp {
    engine: Engine,
    /// Path used by Save/Load.
    document_path: PathBuf,
    /// Transient status message shown in the toolbar.
    status: String,
}

impl WhiteboardApp {
    /// Construct the app with a fresh, empty document.
    pub fn new() -> Self {
        Self {
            engine: Engine::new(),
            document_path: PathBuf::from(DOCUMENT_FILE),
            status: String::new(),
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
                self.draw_selection_overlay(&painter, origin);
                self.draw_tool_cursor(ctx, &response, &painter);

                // Keep animating while interacting or scrolling.
                if response.dragged() || response.hovered() {
                    ctx.request_repaint();
                }
            });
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
