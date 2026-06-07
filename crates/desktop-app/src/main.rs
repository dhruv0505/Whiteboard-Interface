//! Desktop frontend entry point.
//!
//! This binary is intentionally thin: it owns no document logic. It maps egui
//! input to the engine's device-neutral [`InputEvent`](whiteboard_core::input::InputEvent)s,
//! forwards them, and paints the renderer's output.

mod app;

use app::WhiteboardApp;

fn main() -> eframe::Result<()> {
    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([640.0, 480.0])
            .with_title("Whiteboard"),
        ..Default::default()
    };

    eframe::run_native(
        "Whiteboard",
        native_options,
        Box::new(|cc| {
            app::configure_style(&cc.egui_ctx);
            Ok(Box::new(WhiteboardApp::new()))
        }),
    )
}
