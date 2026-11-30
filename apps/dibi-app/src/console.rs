//! The window under the work area. One place for everything that is SQL but not a result:
//! **Log** (every statement the connection sent, with its time and outcome), **Structure** (the table's
//! `CREATE` statement, as the driver prints it) and **Changes** (the SQL of the edits that are staged).

use std::collections::VecDeque;
use std::time::SystemTime;

use dibi_db::{LogEntry, Object};
use eframe::egui::{self, Color32, RichText};

use crate::sql_highlight;

/// Entries kept in the log window; older ones scroll away.
const LOG_KEEP: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Log,
    Structure,
    Changes,
}

/// The definition of one table, as read from the server.
struct Structure {
    key: (String, String),
    text: Result<String, String>,
}

/// What the console needs to know about the tab on screen.
pub struct Context<'a> {
    /// The table the tab shows, if it is a table tab.
    pub table: Option<&'a Object>,
    /// The SQL of the staged edits (`None` when the tab cannot be edited).
    pub changes: Option<Result<Vec<String>, String>>,
    pub pending: usize,
    pub can_commit: bool,
}

/// What the user asked of the console.
pub enum Action {
    ClearLog,
    /// The structure of this table is wanted.
    ReadStructure(Object),
    /// Open this text in a new query tab.
    OpenQuery(String),
    Commit,
    Discard,
}

pub struct Console {
    pub open: bool,
    pub page: Page,
    /// Colour SQL here and in the editor.
    pub highlight: bool,
    log: VecDeque<LogEntry>,
    structure: Option<Structure>,
    /// The table whose structure was asked for and has not arrived yet.
    loading: Option<(String, String)>,
}

impl Default for Console {
    fn default() -> Self {
        Self {
            open: false,
            page: Page::Log,
            highlight: true,
            log: VecDeque::new(),
            structure: None,
            loading: None,
        }
    }
}

impl Console {
    /// A new connection: the log and the structures belong to the old one.
    pub fn reset(&mut self) {
        self.log.clear();
        self.structure = None;
        self.loading = None;
    }

    /// The connection went away: a structure that was being read will never arrive, so ask for it again when asked.
    pub fn connection_lost(&mut self) {
        self.loading = None;
    }

    pub fn push_log(&mut self, entries: Vec<LogEntry>) {
        self.log.extend(entries);
        while self.log.len() > LOG_KEEP {
            self.log.pop_front();
        }
    }

    pub fn clear_log(&mut self) {
        self.log.clear();
    }

    #[cfg(test)]
    fn log_len(&self) -> usize {
        self.log.len()
    }

    /// The definition of `object` arrived.
    pub fn set_structure(&mut self, object: &Object, text: Result<String, String>) {
        let key = (object.container.clone(), object.name.clone());
        if self.loading.as_ref() == Some(&key) {
            self.loading = None;
        }
        self.structure = Some(Structure { key, text });
    }

    /// Show a page, opening the window.
    pub fn show_page(&mut self, page: Page) {
        self.open = true;
        self.page = page;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, cx: &Context<'_>) -> Vec<Action> {
        let mut actions = Vec::new();
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.page, Page::Log, "Log");
            ui.selectable_value(&mut self.page, Page::Structure, "Structure");
            let changes = if cx.pending > 0 {
                format!("Changes ({})", cx.pending)
            } else {
                "Changes".to_string()
            };
            let label = if cx.pending > 0 {
                RichText::new(changes).color(Color32::from_rgb(210, 170, 70))
            } else {
                RichText::new(changes)
            };
            ui.selectable_value(&mut self.page, Page::Changes, label);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button("×")
                    .on_hover_text("Hide (Ctrl+J)")
                    .clicked()
                {
                    self.open = false;
                }
                ui.checkbox(&mut self.highlight, "Enable syntax highlighting");
                if self.page == Page::Log {
                    if ui
                        .add_enabled(!self.log.is_empty(), egui::Button::new("Clear"))
                        .on_hover_text("Empty the log")
                        .clicked()
                    {
                        actions.push(Action::ClearLog);
                    }
                    if ui
                        .add_enabled(!self.log.is_empty(), egui::Button::new("Copy"))
                        .on_hover_text("Copy the whole log")
                        .clicked()
                    {
                        ui.ctx().copy_text(self.log_text());
                    }
                }
            });
        });
        ui.separator();
        match self.page {
            Page::Log => self.log_page(ui),
            Page::Structure => self.structure_page(ui, cx, &mut actions),
            Page::Changes => self.changes_page(ui, cx, &mut actions),
        }
        actions
    }

    fn log_text(&self) -> String {
        let mut out = String::new();
        for entry in &self.log {
            out.push_str(&header(entry));
            out.push('\n');
            out.push_str(&entry.sql);
            if !entry.sql.trim_end().ends_with(';') {
                out.push(';');
            }
            out.push('\n');
            if let Some(error) = &entry.error {
                out.push_str(&format!("-- error: {error}\n"));
            }
            out.push('\n');
        }
        out
    }

    fn log_page(&self, ui: &mut egui::Ui) {
        if self.log.is_empty() {
            ui.weak(
                "Nothing has been sent to the server yet. Every statement DiBi runs shows up here.",
            );
            return;
        }
        let font = egui::TextStyle::Monospace.resolve(ui.style());
        let row = ui.fonts_mut(|f| f.row_height(&font));
        let (dark, normal) = (ui.visuals().dark_mode, ui.visuals().text_color());
        let weak = ui.visuals().weak_text_color();
        let gap = 8.0;
        // Entry heights are known without laying them out (no wrapping), so only the ones in view are drawn.
        let height = |e: &LogEntry| -> f32 {
            let lines = 1
                + e.sql.lines().count().max(1)
                + e.error.as_ref().map_or(0, |m| m.lines().count().max(1));
            lines as f32 * row + gap
        };
        egui::ScrollArea::both()
            .id_salt("log_scroll")
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show_viewport(ui, |ui, viewport| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let total: f32 = self.log.iter().map(height).sum();
                ui.set_height(total);
                let mut y = 0.0;
                for entry in &self.log {
                    let h = height(entry);
                    if y + h < viewport.top() || y > viewport.bottom() {
                        y += h;
                        continue;
                    }
                    let rect = egui::Rect::from_min_size(
                        ui.min_rect().min + egui::vec2(0.0, y),
                        egui::vec2(ui.available_width(), h),
                    );
                    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(RichText::new(header(entry)).font(font.clone()).color(weak));
                        let job = if self.highlight {
                            sql_highlight::layout_job(&entry.sql, font.clone(), normal, dark)
                        } else {
                            egui::text::LayoutJob::simple(
                                entry.sql.clone(),
                                font.clone(),
                                normal,
                                f32::INFINITY,
                            )
                        };
                        ui.add(egui::Label::new(job).extend());
                        if let Some(error) = &entry.error {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("-- error: {error}"))
                                        .font(font.clone())
                                        .color(Color32::LIGHT_RED),
                                )
                                .extend(),
                            );
                        }
                    });
                    y += h;
                }
            });
    }

    fn structure_page(&mut self, ui: &mut egui::Ui, cx: &Context<'_>, actions: &mut Vec<Action>) {
        let Some(object) = cx.table else {
            ui.weak("Open a table to see its structure: the statement that creates it.");
            return;
        };
        let key = (object.container.clone(), object.name.clone());
        let current = self.structure.as_ref().is_some_and(|s| s.key == key);
        if !current && self.loading.as_ref() != Some(&key) {
            self.loading = Some(key.clone());
            actions.push(Action::ReadStructure(object.clone()));
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{}.{}", object.container, object.name)).strong());
            if ui.small_button("Reload").clicked() {
                self.structure = None;
                self.loading = None;
            }
            if let Some(Structure {
                text: Ok(text),
                key: k,
            }) = &self.structure
                && *k == key
            {
                if ui.small_button("Copy").clicked() {
                    ui.ctx().copy_text(text.clone());
                }
                if ui
                    .small_button("Open in query tab")
                    .on_hover_text("Edit it there, or run it against another database")
                    .clicked()
                {
                    actions.push(Action::OpenQuery(text.clone()));
                }
            }
        });
        match &self.structure {
            Some(s) if s.key == key => match &s.text {
                Ok(text) => sql_view(ui, "structure_scroll", text, self.highlight),
                Err(message) => {
                    ui.colored_label(Color32::LIGHT_RED, message);
                }
            },
            _ => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("reading the structure");
                });
            }
        }
    }

    fn changes_page(&mut self, ui: &mut egui::Ui, cx: &Context<'_>, actions: &mut Vec<Action>) {
        let Some(changes) = &cx.changes else {
            ui.weak(
                "Open a table to stage changes. Edits wait here, as SQL, until you commit them.",
            );
            return;
        };
        let text = match changes {
            Ok(statements) if statements.is_empty() => None,
            Ok(statements) => Some(statements.join(";\n") + ";"),
            Err(e) => {
                ui.colored_label(Color32::LIGHT_RED, e);
                return;
            }
        };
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
            ui.weak("Nothing is sent until you commit.");
        });
        match &text {
            Some(text) => sql_view(ui, "changes_scroll", text, self.highlight),
            None => {
                ui.weak("No staged changes.");
            }
        }
    }
}

/// Read-only SQL, selectable, in a scroll area that fills the space.
fn sql_view(ui: &mut egui::Ui, id: &str, text: &str, highlight: bool) {
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let (dark, normal) = (ui.visuals().dark_mode, ui.visuals().text_color());
    egui::ScrollArea::both()
        .id_salt(id)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let job = if highlight {
                sql_highlight::layout_job(text, font, normal, dark)
            } else {
                egui::text::LayoutJob::simple(text.to_owned(), font, normal, f32::INFINITY)
            };
            ui.add(egui::Label::new(job).extend().selectable(true));
        });
}

/// `-- 2026-11-05 10:20:30.123 UTC  (12 ms, 3 rows)`: the line above a statement in the log.
fn header(entry: &LogEntry) -> String {
    let outcome = match (&entry.error, entry.rows) {
        (Some(_), _) => "failed".to_string(),
        (None, Some(1)) => "1 row".to_string(),
        (None, Some(n)) => format!("{n} rows"),
        (None, None) => "ok".to_string(),
    };
    format!(
        "-- {} UTC  ({} ms, {outcome})",
        format_time(entry.at),
        entry.elapsed.as_millis()
    )
}

/// `2026-11-05 10:20:30.123` in UTC. The standard library has no calendar, and local time would need a
/// time-zone database, which is not worth a dependency in a tool that must stay small.
pub fn format_time(at: SystemTime) -> String {
    let since = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = since.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{:03}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        since.subsec_millis()
    )
}

/// Days since 1970-01-01 to (year, month, day) in the proleptic Gregorian calendar
/// (Howard Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(secs: u64, millis: u32) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::new(secs, millis * 1_000_000)
    }

    #[test]
    fn formats_known_instants() {
        assert_eq!(format_time(at(0, 0)), "1970-01-01 00:00:00.000");
        assert_eq!(
            format_time(at(1_700_000_000, 42)),
            "2023-11-14 22:13:20.042"
        );
        // A leap day and the day after it.
        assert_eq!(format_time(at(1_709_164_800, 0)), "2024-02-29 00:00:00.000");
        assert_eq!(
            format_time(at(1_709_251_199, 999)),
            "2024-02-29 23:59:59.999"
        );
        assert_eq!(format_time(at(1_709_251_200, 0)), "2024-03-01 00:00:00.000");
        // The turn of a century that is not a leap year, and one that is.
        assert_eq!(format_time(at(4_107_542_400, 0)), "2100-03-01 00:00:00.000");
        assert_eq!(format_time(at(951_782_400, 0)), "2000-02-29 00:00:00.000");
    }

    fn entry(rows: Option<usize>, error: Option<&str>) -> LogEntry {
        LogEntry {
            at: at(0, 7),
            sql: "SELECT 1".into(),
            elapsed: Duration::from_millis(12),
            rows,
            error: error.map(String::from),
        }
    }

    #[test]
    fn headers_say_what_happened() {
        assert_eq!(
            header(&entry(Some(3), None)),
            "-- 1970-01-01 00:00:00.007 UTC  (12 ms, 3 rows)"
        );
        assert!(header(&entry(Some(1), None)).ends_with("1 row)"));
        assert!(header(&entry(None, Some("boom"))).ends_with("failed)"));
    }

    #[test]
    fn a_structure_that_was_being_read_when_the_connection_dropped_is_asked_for_again() {
        let mut console = Console {
            loading: Some(("public".into(), "t".into())),
            ..Console::default()
        };
        console.connection_lost();
        assert!(console.loading.is_none());
    }

    #[test]
    fn the_log_keeps_the_newest_entries() {
        let mut console = Console::default();
        console.push_log((0..LOG_KEEP + 10).map(|_| entry(Some(1), None)).collect());
        assert_eq!(console.log_len(), LOG_KEEP);
        console.clear_log();
        assert_eq!(console.log_len(), 0);
    }

    #[test]
    fn a_structure_answer_ends_the_wait_for_that_table() {
        let object = Object {
            container: "public".into(),
            kind: "tables",
            name: "t".into(),
            detail: String::new(),
            info: String::new(),
        };
        let mut console = Console {
            loading: Some(("public".into(), "t".into())),
            ..Console::default()
        };
        console.set_structure(&object, Ok("CREATE TABLE t ()".into()));
        assert!(console.loading.is_none());
        assert!(console.structure.is_some());
        // The log text can be copied whole.
        console.push_log(vec![entry(Some(1), None), entry(None, Some("boom"))]);
        let text = console.log_text();
        assert!(text.contains("SELECT 1;"));
        assert!(text.contains("-- error: boom"));
    }
}
