//! The SQL editor of a query tab: line numbers, the cursor position, and which part of the text to run.

use std::ops::Range;

use eframe::egui::{self, Align2};

use crate::sql_highlight::{self, Kind};
use crate::tabs::{Cursor, Tab};

/// What the user asked of the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// The selection, or the statement the cursor is in (Ctrl+Enter).
    RunCurrent,
    /// The whole text (Ctrl+Shift+Enter).
    RunAll,
    Cancel,
}

/// Draws the editor and the row of buttons under it.
pub fn show(ui: &mut egui::Ui, tab: &mut Tab, highlight: bool, busy: bool) -> Option<Action> {
    let mut action = None;
    // The more specific shortcut first: Ctrl+Enter alone also matches when Shift is held.
    if ui.input_mut(|i| {
        i.consume_key(
            egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
            egui::Key::Enter,
        )
    }) {
        action = Some(Action::RunAll);
    } else if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter)) {
        action = Some(Action::RunCurrent);
    }

    egui::Panel::bottom(("editor_bar", tab.id))
        .show_separator_line(false)
        .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(0, 3)))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!busy, egui::Button::new("Run (Ctrl+Enter)"))
                    .on_hover_text("Runs the selected text, or the statement the cursor is in")
                    .clicked()
                {
                    action = Some(Action::RunCurrent);
                }
                if ui
                    .add_enabled(!busy, egui::Button::new("Run All"))
                    .on_hover_text("Runs all the text (Ctrl+Shift+Enter)")
                    .clicked()
                {
                    action = Some(Action::RunAll);
                }
                if ui.add_enabled(busy, egui::Button::new("Cancel")).clicked() {
                    action = Some(Action::Cancel);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (line, column) = line_column(&tab.sql, tab.cursor.primary);
                    ui.weak(format!("line {line}, column {column}"));
                });
            });
        });

    egui::CentralPanel::default()
        .frame(egui::Frame::NONE)
        .show(ui, |ui| text_area(ui, tab, highlight));
    action
}

fn text_area(ui: &mut egui::Ui, tab: &mut Tab, highlight: bool) {
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let (dark, normal, weak) = (
        ui.visuals().dark_mode,
        ui.visuals().text_color(),
        ui.visuals().weak_text_color(),
    );
    let digits = tab
        .sql
        .matches('\n')
        .count()
        .saturating_add(1)
        .to_string()
        .len()
        .max(2);
    let char_width = ui
        .painter()
        .layout_no_wrap("0".into(), font.clone(), normal)
        .size()
        .x;
    let gutter = digits as f32 * char_width + 14.0;
    let cursor_line = line_column(&tab.sql, tab.cursor.primary).0;

    egui::ScrollArea::vertical()
        .id_salt(("sql_scroll", tab.id))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                let gutter_left = ui.cursor().min.x;
                ui.add_space(gutter);
                let mut layouter = |ui: &egui::Ui, text: &dyn egui::TextBuffer, wrap: f32| {
                    let mut job = if highlight {
                        sql_highlight::layout_job(text.as_str(), font.clone(), normal, dark)
                    } else {
                        egui::text::LayoutJob::simple(
                            text.as_str().to_owned(),
                            font.clone(),
                            normal,
                            wrap,
                        )
                    };
                    job.wrap.max_width = wrap;
                    ui.painter().layout_job(job)
                };
                let output = egui::TextEdit::multiline(&mut tab.sql)
                    .id_salt(("sql_edit", tab.id))
                    .font(egui::TextStyle::Monospace)
                    .layouter(&mut layouter)
                    .frame(egui::Frame::NONE)
                    .lock_focus(true)
                    .desired_rows(8)
                    .desired_width(f32::INFINITY)
                    .show(ui);
                if let Some(range) = output.cursor_range {
                    tab.cursor = Cursor {
                        primary: range.primary.index.into(),
                        secondary: range.secondary.index.into(),
                    };
                }
                // Line numbers: one per logical line, found from the laid-out rows so wrapped lines count once.
                let clip = ui.clip_rect();
                let right = gutter_left + gutter - 8.0;
                let mut number = 0usize;
                let mut starts_line = true;
                for placed in &output.galley.rows {
                    if starts_line {
                        number += 1;
                        let y = output.galley_pos.y + placed.pos.y;
                        if y + placed.row.size.y >= clip.top() && y <= clip.bottom() {
                            let color = if number == cursor_line { normal } else { weak };
                            ui.painter().text(
                                egui::pos2(right, y),
                                Align2::RIGHT_TOP,
                                number.to_string(),
                                font.clone(),
                                color,
                            );
                        }
                    }
                    starts_line = placed.ends_with_newline;
                }
                // A separator between the numbers and the text.
                let line_x = gutter_left + gutter - 4.0;
                ui.painter().vline(
                    line_x,
                    output.response.rect.y_range(),
                    egui::Stroke::new(1.0, weak.gamma_multiply(0.4)),
                );
            });
        });
}

/// 1-based line and column of the character at `char_index`.
pub fn line_column(text: &str, char_index: usize) -> (usize, usize) {
    let mut line = 1;
    let mut column = 1;
    for ch in text.chars().take(char_index) {
        if ch == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    (line, column)
}

/// Byte offset of the character at `char_index`; the end of the text when it is past it.
fn byte_of(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(i, _)| i)
}

/// The statements of `sql` as byte ranges, split at a `;` that is not inside a string, a comment or a
/// quoted name. A range includes its `;`. Pieces with nothing but whitespace and comments are dropped.
pub fn statements(sql: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut start = 0;
    let mut meaningful = false;
    let mut offset = 0;
    for (kind, run) in sql_highlight::tokenize(sql) {
        match kind {
            Kind::Plain => {
                for (i, ch) in run.char_indices() {
                    if ch == ';' {
                        let end = offset + i + 1;
                        if meaningful {
                            found.push(start..end);
                        }
                        start = end;
                        meaningful = false;
                    } else if !ch.is_whitespace() {
                        meaningful = true;
                    }
                }
            }
            Kind::Comment => {}
            _ => meaningful = true,
        }
        offset += run.len();
    }
    if meaningful {
        found.push(start..sql.len());
    }
    // Leading whitespace belongs to no statement.
    found
        .into_iter()
        .map(|r| {
            let lead = sql[r.clone()].len() - sql[r.clone()].trim_start().len();
            (r.start + lead)..r.end
        })
        .collect()
}

/// The statement the cursor is in or at the end of; between two statements, the one before it.
pub fn statement_at(sql: &str, char_index: usize) -> Option<Range<usize>> {
    let at = byte_of(sql, char_index);
    let all = statements(sql);
    all.iter()
        .find(|r| r.start <= at && at <= r.end)
        .or_else(|| all.iter().rev().find(|r| r.end < at))
        .or(all.first())
        .cloned()
}

/// The text a run should send: the selection if there is one, else the current statement, else everything.
pub fn text_to_run(sql: &str, cursor: Cursor, all: bool) -> String {
    if all {
        return sql.trim().to_string();
    }
    if cursor.primary != cursor.secondary {
        let (a, b) = (
            byte_of(sql, cursor.primary.min(cursor.secondary)),
            byte_of(sql, cursor.primary.max(cursor.secondary)),
        );
        let selected = sql[a..b].trim();
        if !selected.is_empty() {
            return selected.to_string();
        }
    }
    match statement_at(sql, cursor.primary) {
        Some(range) => sql[range].trim().to_string(),
        None => sql.trim().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(sql: &str) -> Vec<&str> {
        statements(sql).into_iter().map(|r| &sql[r]).collect()
    }

    #[test]
    fn splits_at_semicolons_outside_strings_and_comments() {
        assert_eq!(
            texts("select 1; select ';' , \"a;b\" -- not; this\n; /* x; */ select 3"),
            vec![
                "select 1;",
                "select ';' , \"a;b\" -- not; this\n;",
                "/* x; */ select 3"
            ]
        );
    }

    #[test]
    fn empty_pieces_and_comments_alone_are_not_statements() {
        assert_eq!(texts(";; select 1;;"), vec!["select 1;"]);
        assert_eq!(texts("-- nothing here\n"), Vec::<&str>::new());
        assert_eq!(texts("  \n "), Vec::<&str>::new());
        assert_eq!(texts("select 1; -- trailing"), vec!["select 1;"]);
    }

    #[test]
    fn the_statement_at_the_cursor() {
        let sql = "select 1;\nselect 2;\n\nselect 3";
        // Inside the second statement.
        assert_eq!(&sql[statement_at(sql, 14).unwrap()], "select 2;");
        // Right after the first semicolon still belongs to it.
        assert_eq!(&sql[statement_at(sql, 9).unwrap()], "select 1;");
        // On the blank line between statements: the one before.
        assert_eq!(&sql[statement_at(sql, 20).unwrap()], "select 2;");
        // At the very end: the last one, which has no semicolon.
        assert_eq!(
            &sql[statement_at(sql, sql.chars().count()).unwrap()],
            "select 3"
        );
        assert!(statement_at("", 0).is_none());
    }

    #[test]
    fn what_a_run_sends() {
        let sql = "select 1;\nselect 2;";
        let at = |primary, secondary| Cursor { primary, secondary };
        assert_eq!(text_to_run(sql, at(2, 2), false), "select 1;");
        assert_eq!(text_to_run(sql, at(12, 12), false), "select 2;");
        // A selection wins, either way round.
        assert_eq!(text_to_run(sql, at(0, 8), false), "select 1");
        assert_eq!(text_to_run(sql, at(8, 0), false), "select 1");
        // Run All ignores the cursor.
        assert_eq!(text_to_run(sql, at(2, 2), true), sql);
        // Nothing but whitespace selected falls back to the statement.
        assert_eq!(text_to_run(sql, at(9, 10), false), "select 1;");
    }

    #[test]
    fn multibyte_text_is_cut_on_characters() {
        let sql = "select 'é';\nselect 'ü'";
        assert_eq!(
            text_to_run(
                sql,
                Cursor {
                    primary: 15,
                    secondary: 15
                },
                false
            ),
            "select 'ü'"
        );
        assert_eq!(line_column(sql, 15), (2, 4));
    }

    #[test]
    fn line_and_column_start_at_one() {
        assert_eq!(line_column("", 0), (1, 1));
        assert_eq!(line_column("ab\ncd", 4), (2, 2));
        assert_eq!(line_column("ab\n", 3), (2, 1));
    }
}
