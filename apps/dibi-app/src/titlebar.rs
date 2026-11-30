//! The title bar the app draws itself. On macOS the window has no title text and its content runs up
//! to the top edge (`main.rs`), so the first row of every screen *is* the title bar: the close,
//! minimise and zoom buttons float over its left end and the screen puts its own controls in it.
//! Elsewhere the system keeps its title bar and this is just the first row.

use eframe::egui::{self, Align, Layout, PointerButton, Sense, UiBuilder, ViewportCommand};

/// Height of the row: the traffic lights are about 14 pt from the top, so this keeps them centred.
pub const HEIGHT: f32 = 34.0;

/// Room the traffic lights take at the left end of a window-wide bar.
pub const LIGHTS: f32 = if cfg!(target_os = "macos") { 78.0 } else { 0.0 };

/// Makes `rect` drag the window and zoom it on a double click, like a native title bar. Widgets added
/// after this call sit on top and keep their own clicks.
pub fn drag_region(ui: &mut egui::Ui, rect: egui::Rect) {
    let response = ui.interact(
        rect,
        ui.scope_id().with("titlebar-drag"),
        Sense::click_and_drag(),
    );
    if response.drag_started_by(PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
    if response.double_clicked() {
        let zoomed = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
        ui.ctx()
            .send_viewport_cmd(ViewportCommand::Maximized(!zoomed));
    }
}

/// A top panel that is the title bar. `inset` is the empty space at its left (`LIGHTS` when the traffic
/// lights are over it); `content` lays out left to right, centred vertically.
pub fn bar<R>(
    ui: &mut egui::Ui,
    id: &str,
    inset: f32,
    content: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let frame = egui::Frame::NONE.fill(ui.visuals().panel_fill);
    egui::Panel::top(id)
        .exact_size(HEIGHT)
        .frame(frame)
        .show(ui, |ui| {
            let rect = ui.max_rect();
            drag_region(ui, rect);
            let inner = egui::Rect::from_min_max(
                egui::pos2(rect.min.x + inset, rect.min.y),
                egui::pos2(rect.max.x - 12.0, rect.max.y),
            );
            let builder = UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::left_to_right(Align::Center));
            ui.scope_builder(builder, content).inner
        })
        .inner
}

/// The sidebar toggle: a window with its left pane marked, filled while the sidebar is open. Returns
/// true when it was clicked.
pub fn sidebar_toggle(ui: &mut egui::Ui, open: bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(30.0, 24.0), Sense::click());
    let color = if response.hovered() {
        ui.visuals().strong_text_color()
    } else {
        ui.visuals().weak_text_color()
    };
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, 6.0, ui.visuals().widgets.hovered.weak_bg_fill);
    }
    let icon = egui::Rect::from_center_size(rect.center(), egui::vec2(15.0, 12.0));
    let stroke = egui::Stroke::new(1.3, color);
    let painter = ui.painter();
    painter.rect_stroke(icon, 2.5, stroke, egui::StrokeKind::Inside);
    let pane = icon.left() + 5.5;
    if open {
        let filled = egui::Rect::from_min_max(
            icon.min + egui::vec2(1.0, 1.0),
            egui::pos2(pane, icon.max.y - 1.0),
        );
        painter.rect_filled(filled, 1.5, color.gamma_multiply(0.55));
    }
    painter.line_segment(
        [
            egui::pos2(pane, icon.top()),
            egui::pos2(pane, icon.bottom()),
        ],
        stroke,
    );
    let tip = if open {
        "Hide the sidebar (Ctrl+B)"
    } else {
        "Show the sidebar (Ctrl+B)"
    };
    response.on_hover_text(tip).clicked()
}
