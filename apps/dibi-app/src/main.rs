// A release build on Windows is a window app: no console window opens behind it. Debug builds keep the console for logs.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;

// The business logic lives in `dibi-core`; the app reaches it through these paths.
pub use dibi_core::{config, vault};

mod changes;
mod connections;
mod console;
mod details;
mod editor;
mod explorer;
mod grid;
mod sql_highlight;
mod tabs;
mod titlebar;
mod tunnel;
mod welcome;
mod worker;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            // The title stays for Mission Control and the Dock, but macOS does not draw it: the
            // window's content runs under a transparent title bar (see `titlebar.rs`).
            .with_title("DiBi")
            .with_title_shown(false)
            .with_titlebar_shown(false)
            .with_fullsize_content_view(true)
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 500.0]),
        ..Default::default()
    };
    eframe::run_native(
        "DiBi",
        options,
        Box::new(|cc| Ok(Box::new(app::DibiApp::new(cc)))),
    )
}
