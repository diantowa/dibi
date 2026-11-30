//! The Changes panel on the right: the edits staged in the tab on screen, as the SQL Commit will send, and the
//! other tabs that have edits waiting. Nothing here is sent until Commit (docs/editing.md); the panel only
//! makes what is staged impossible to miss.

use eframe::egui::{self, Align, Color32, Layout, RichText};

/// The colour of staged work everywhere: the tab strip, the sidebar mark, this panel.
pub const STAGED: Color32 = Color32::from_rgb(210, 170, 70);

/// What the panel needs to know.
pub struct Context<'a> {
    /// The SQL of the staged edits of the tab on screen (`None` when that tab cannot be edited).
    pub changes: Option<Result<Vec<String>, String>>,
    pub pending: usize,
    pub can_commit: bool,
    /// Other tabs with staged edits: (index in the strip, title, how many).
    pub others: Vec<(usize, &'a str, usize)>,
    pub highlight: bool,
}

pub enum Action {
    Commit,
    Discard,
    /// Bring the tab with this index forward.
    Select(usize),
}

pub fn show(ui: &mut egui::Ui, cx: &Context<'_>) -> Vec<Action> {
    let mut actions = Vec::new();
    let text = match &cx.changes {
        Some(Ok(statements)) if !statements.is_empty() => Some(statements.join(";\n") + ";"),
        _ => None,
    };
    ui.horizontal(|ui| {
        ui.strong("Changes");
        let count = RichText::new(format!("{} staged", cx.pending)).small();
        ui.label(if cx.pending > 0 {
            count.color(STAGED)
        } else {
            count.weak()
        });
    });
    ui.separator();
    // The buttons sit at the bottom, under the SQL, so the eye reads what will be sent before the button that sends it.
    ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    cx.can_commit,
                    egui::Button::new(format!("Commit ({})", cx.pending)),
                )
                .on_hover_text("Ctrl+S")
                .clicked()
            {
                actions.push(Action::Commit);
            }
            if ui
                .add_enabled(cx.pending > 0, egui::Button::new("Discard"))
                .clicked()
            {
                actions.push(Action::Discard);
            }
            if let Some(text) = &text
                && ui.button("Copy").clicked()
            {
                ui.ctx().copy_text(text.clone());
            }
        });
        ui.separator();
        ui.with_layout(Layout::top_down(Align::Min), |ui| {
            if !cx.others.is_empty() {
                ui.weak("Also staged in other tabs:");
                for &(index, title, count) in &cx.others {
                    let line = RichText::new(format!("\u{2022} {title}  ({count})")).color(STAGED);
                    if ui
                        .selectable_label(false, line)
                        .on_hover_text("Show this tab")
                        .clicked()
                    {
                        actions.push(Action::Select(index));
                    }
                }
                ui.separator();
            }
            match (&cx.changes, &text) {
                (None, _) => {
                    ui.weak("Open a table to stage changes. Edits wait here, as SQL, until you commit them.");
                }
                (Some(Err(e)), _) => {
                    ui.colored_label(Color32::LIGHT_RED, e);
                }
                (Some(Ok(_)), None) => {
                    ui.weak("No staged changes in this tab.");
                }
                (Some(Ok(_)), Some(text)) => {
                    ui.weak("Nothing is sent until you commit.");
                    crate::console::sql_view(ui, "changes_scroll", text, cx.highlight);
                }
            }
        });
    });
    actions
}
