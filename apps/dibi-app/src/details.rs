//! The Details panel on the right: the fields of the selected row (or rows) as a form. Values can be typed here
//! as well as in the grid, they go through the same staged edits, and a field that cannot be changed is shown
//! greyed with the reason. Several rows selected show "Multiple values" where they differ, and typing sets the
//! field on all of them.

use dibi_db::{QueryResult, TableInfo};
use eframe::egui::{self, Color32, RichText};

use crate::grid::{Edits, GridView, Mode, Shown};

/// How many characters before a value gets a taller, multi-line box.
const LONG: usize = 100;

#[derive(Default)]
pub struct Details {
    /// The "Search for field" box.
    pub search: String,
}

/// Whether every selected row shows the same value in a column (so one value can be displayed for them).
pub fn all_same(shown: &[Shown]) -> bool {
    shown
        .windows(2)
        .all(|w| w[0].text == w[1].text && w[0].unset == w[1].unset)
}

/// The grey text in an empty box: what the empty box means.
pub fn hint(shown: &[Shown]) -> &'static str {
    if !all_same(shown) {
        "Multiple values"
    } else if shown.first().is_some_and(|s| s.unset) {
        "DEFAULT"
    } else if shown.first().is_some_and(|s| s.text.is_none()) {
        "NULL"
    } else {
        ""
    }
}

/// Fields whose name contains every word of the search, ignoring case, as column indexes.
pub fn matching_fields(columns: &[String], search: &str) -> Vec<usize> {
    let words: Vec<String> = search.split_whitespace().map(str::to_lowercase).collect();
    (0..columns.len())
        .filter(|&c| {
            let name = columns[c].to_lowercase();
            words.iter().all(|w| name.contains(w))
        })
        .collect()
}

impl Details {
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        result: &QueryResult,
        info: &TableInfo,
        edits: &mut Edits,
        view: &GridView,
        mode: Mode,
    ) {
        ui.add_space(4.0);
        ui.label(RichText::new("Details").strong());
        ui.add(
            egui::TextEdit::singleline(&mut self.search)
                .hint_text("Search for field")
                .desired_width(f32::INFINITY),
        );
        ui.add_space(4.0);

        let total = edits.total_rows(result);
        let rows: Vec<usize> = view
            .selected_rows()
            .iter()
            .copied()
            .filter(|&r| r < total)
            .collect();
        if rows.is_empty() || result.columns.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| ui.weak("No row selected"));
            return;
        }
        if rows.len() > 1 {
            ui.weak(format!("{} rows selected", rows.len()));
        }
        let dark = ui.visuals().dark_mode;
        let changed_bg = if dark {
            Color32::from_rgb(70, 60, 20)
        } else {
            Color32::from_rgb(255, 240, 180)
        };
        let new_bg = if dark {
            Color32::from_rgb(25, 65, 35)
        } else {
            Color32::from_rgb(205, 240, 210)
        };

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for c in matching_fields(&result.columns, &self.search) {
                    self.field(ui, result, info, edits, mode, &rows, c, changed_bg, new_bg);
                }
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn field(
        &self,
        ui: &mut egui::Ui,
        result: &QueryResult,
        info: &TableInfo,
        edits: &mut Edits,
        mode: Mode,
        rows: &[usize],
        c: usize,
        changed_bg: Color32,
        new_bg: Color32,
    ) {
        let name = &result.columns[c];
        let shown: Vec<Shown> = rows.iter().map(|&r| edits.shown(result, r, c)).collect();
        // Rows that can take an edit in this column, and why the others cannot.
        let editable: Vec<usize> = rows
            .iter()
            .copied()
            .filter(|&r| edits.lock_reason(result, info, mode, r, c).is_none())
            .collect();
        let reason = rows
            .iter()
            .find_map(|&r| edits.lock_reason(result, info, mode, r, c));
        let same = all_same(&shown);

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(name).strong());
            if info.primary_key.contains(name) {
                ui.weak("pk");
            }
            let any_new = rows.iter().any(|&r| r >= result.rows.len());
            let any_edited = shown.iter().any(|s| s.changed);
            if any_new {
                ui.colored_label(Color32::from_rgb(110, 190, 120), "new");
            } else if any_edited {
                ui.colored_label(Color32::from_rgb(210, 170, 70), "edited");
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(column) = info.column(name) {
                    ui.weak(&column.data_type);
                }
            });
        });

        let mut buffer = if same {
            shown[0].text.clone().unwrap_or_default()
        } else {
            String::new()
        };
        let multiline = buffer.contains('\n') || buffer.chars().count() > LONG;
        let any_new = rows.iter().any(|&r| r >= result.rows.len());
        let any_changed = shown.iter().any(|s| s.changed);
        let background = match (any_new, any_changed) {
            (true, _) => Some(new_bg),
            (false, true) => Some(changed_bg),
            _ => None,
        };
        let hint_text = hint(&shown);
        let can_edit = !editable.is_empty() && editable.len() == rows.len();
        // A box that asks for infinite width inside a row makes the whole panel grow to fit it, so the width is
        // what is left after the "..." button.
        let box_width = (ui.available_width() - if can_edit { 40.0 } else { 8.0 }).max(80.0);
        ui.horizontal(|ui| {
            // Built here, so the box's borrow of the buffer ends before the buffer is read again below.
            let mut edit = if multiline {
                egui::TextEdit::multiline(&mut buffer).desired_rows(3)
            } else {
                egui::TextEdit::singleline(&mut buffer)
            }
            .id_salt(("detail", c))
            .hint_text(hint_text)
            .desired_width(box_width);
            if let Some(bg) = background {
                edit = edit.background_color(bg);
            }
            let response = ui.add_enabled(can_edit, edit);
            let response = match reason {
                Some(why) if !can_edit => response.on_disabled_hover_text(why),
                _ => response,
            };
            if response.changed() && can_edit {
                for &r in &editable {
                    edits.set_text(result, r, c, buffer.clone());
                }
            }
            if can_edit {
                ui.menu_button("...", |ui| {
                    if ui.button("Set NULL").clicked() {
                        for &r in &editable {
                            edits.set_null(result, r, c);
                        }
                        ui.close();
                    }
                    if ui.button("Set empty string").clicked() {
                        for &r in &editable {
                            edits.set_text(result, r, c, String::new());
                        }
                        ui.close();
                    }
                    if any_new && ui.button("Use default").clicked() {
                        for &r in &editable {
                            edits.use_default(result, r, c);
                        }
                        ui.close();
                    }
                    if rows.iter().any(|&r| r < result.rows.len())
                        && any_changed
                        && ui.button("Revert").clicked()
                    {
                        for &r in rows.iter().filter(|&&r| r < result.rows.len()) {
                            edits.revert(r, c);
                        }
                        ui.close();
                    }
                    if same
                        && let Some(text) = &shown[0].text
                        && ui.button("Copy value").clicked()
                    {
                        ui.ctx().copy_text(text.clone());
                        ui.close();
                    }
                });
            }
        });
        if let Some(why) = reason
            && !can_edit
        {
            ui.weak(why);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(text: Option<&str>) -> Shown {
        Shown {
            text: text.map(String::from),
            changed: false,
            unset: false,
        }
    }

    #[test]
    fn equal_values_are_shown_as_one_and_different_ones_as_multiple() {
        assert!(all_same(&[shown(Some("a")), shown(Some("a"))]));
        assert!(!all_same(&[shown(Some("a")), shown(Some("b"))]));
        assert!(
            !all_same(&[shown(Some("a")), shown(None)]),
            "NULL is not an empty string"
        );
        assert!(!all_same(&[shown(Some("")), shown(None)]));
        assert!(all_same(&[shown(None), shown(None)]));
        assert!(all_same(&[]));
    }

    #[test]
    fn the_hint_says_what_an_empty_box_means() {
        assert_eq!(hint(&[shown(None)]), "NULL");
        assert_eq!(
            hint(&[shown(Some(""))]),
            "",
            "an empty string is just empty"
        );
        assert_eq!(
            hint(&[shown(Some("a")), shown(Some("b"))]),
            "Multiple values"
        );
        assert_eq!(
            hint(&[Shown {
                text: None,
                changed: true,
                unset: true
            }]),
            "DEFAULT"
        );
        assert_eq!(hint(&[shown(Some("x"))]), "");
    }

    #[test]
    fn the_field_search_matches_every_word_in_any_order() {
        let cols: Vec<String> = ["kelurahan_kode", "label", "kode", "Estimated_row"]
            .map(String::from)
            .to_vec();
        assert_eq!(matching_fields(&cols, ""), vec![0, 1, 2, 3]);
        assert_eq!(matching_fields(&cols, "kode"), vec![0, 2]);
        assert_eq!(matching_fields(&cols, "KODE kelurahan"), vec![0]);
        assert_eq!(matching_fields(&cols, "row est"), vec![3]);
        assert!(matching_fields(&cols, "nope").is_empty());
    }
}
