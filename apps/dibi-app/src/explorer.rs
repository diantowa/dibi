//! The sidebar: a tree built from what the connected driver says its objects are. The app has no list of
//! "tables and functions" in it; a driver that has views, sequences or nothing but tables gets exactly that.
//!
//! Levels: an optional list of databases to switch to, then the containers the driver reports (schemas such
//! as `doc`, `foo`, `bar`; flattened away when there is only one), then one folder per object kind, then the
//! objects. Folders load when they are first opened.

use std::borrow::Cow;
use std::collections::HashMap;

use dibi_db::{Driver, Icon, Object, ObjectKind, Open};
use eframe::egui::{self, Align2, Color32, FontId, RichText, Sense, Stroke};

/// Rows drawn per folder; more than this and the search box is the way to find the rest.
const MAX_ROWS: usize = 500;
const ROW_H: f32 = 20.0;
const CHAR_W: f32 = 7.2;

enum Load {
    Requested,
    Ready(Vec<Object>),
}

pub enum Action {
    /// A folder was opened and has not been loaded yet.
    Load {
        container: String,
        kind: &'static str,
    },
    /// Double-click on something whose kind opens its rows.
    OpenRows(Object),
    /// Show the statement that defines it.
    Definition(Object),
    /// Show a folder as a list in the grid.
    List {
        container: String,
        kind: &'static str,
    },
    /// Reload a folder.
    Refresh {
        container: String,
        kind: &'static str,
    },
    SwitchDatabase(String),
}

pub struct Explorer {
    pub containers: Vec<String>,
    pub databases: Vec<String>,
    /// The database this connection is on.
    pub database: String,
    items: HashMap<(String, &'static str), Load>,
    pub search: String,
    /// (container, name) of every table with unsaved changes; they are marked in the tree.
    pub pending: Vec<(String, String)>,
    selected: Option<(String, &'static str, String, String)>,
}

impl Default for Explorer {
    fn default() -> Self {
        Self::new(Vec::new(), Vec::new(), String::new())
    }
}

impl Explorer {
    pub fn new(containers: Vec<String>, databases: Vec<String>, database: String) -> Self {
        Self {
            containers,
            databases,
            database,
            items: HashMap::new(),
            search: String::new(),
            pending: Vec::new(),
            selected: None,
        }
    }

    pub fn set_objects(
        &mut self,
        container: String,
        kind: &str,
        items: Vec<Object>,
        driver: &dyn Driver,
    ) {
        if let Some(k) = driver.kind(kind) {
            self.items.insert((container, k.id), Load::Ready(items));
        }
    }

    /// New schemas and databases from the server. Every folder is forgotten, so the ones that are open load again
    /// on the next frame; the search text, the selection and the current database stay.
    pub fn refresh(&mut self, containers: Vec<String>, databases: Vec<String>) {
        self.containers = containers;
        self.databases = databases;
        self.items.clear();
    }

    /// Forget a folder's list so the next open loads it again.
    pub fn forget(&mut self, container: &str, kind: &'static str) {
        self.items.remove(&(container.to_string(), kind));
    }

    pub fn objects(&self, container: &str, kind: &'static str) -> Option<&[Object]> {
        match self.items.get(&(container.to_string(), kind)) {
            Some(Load::Ready(v)) => Some(v),
            _ => None,
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, driver: &dyn Driver) -> Vec<Action> {
        let mut actions = Vec::new();
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Search for item...")
                    .desired_width(ui.available_width() - 8.0),
            );
        });
        ui.add_space(4.0);
        let searching = !self.search.trim().is_empty();
        let explorer = driver.explorer();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.databases.len() > 1 {
                    let header = egui::CollapsingHeader::new(
                        RichText::new(format!("Databases ({})", self.databases.len())).strong(),
                    )
                    .id_salt("databases")
                    .default_open(false);
                    header.show(ui, |ui| {
                        for name in &self.databases.clone() {
                            let current = *name == self.database;
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), ROW_H),
                                Sense::click(),
                            );
                            if resp.hovered() {
                                ui.painter()
                                    .rect_filled(rect, 3.0, ui.visuals().faint_bg_color);
                            }
                            let label = if current {
                                format!("{name}   (current)")
                            } else {
                                name.clone()
                            };
                            ui.painter().text(
                                rect.left_center() + egui::vec2(6.0, 0.0),
                                Align2::LEFT_CENTER,
                                fit(&label, ((rect.width() - 12.0) / CHAR_W) as usize),
                                FontId::proportional(13.0),
                                if current {
                                    ui.visuals().strong_text_color()
                                } else {
                                    ui.visuals().text_color()
                                },
                            );
                            let resp = resp.on_hover_text(if current {
                                "The database this connection is on"
                            } else {
                                "Double-click to switch to it"
                            });
                            if resp.double_clicked() && !current {
                                actions.push(Action::SwitchDatabase(name.clone()));
                            }
                        }
                    });
                }

                let flat = self.containers.len() <= 1;
                // Only the driver's default container starts open (the first one, if the default is absent).
                let default_open = if self
                    .containers
                    .iter()
                    .any(|c| c == driver.default_container())
                {
                    driver.default_container().to_string()
                } else {
                    self.containers.first().cloned().unwrap_or_default()
                };
                for container in self.containers.clone() {
                    if searching && !self.container_may_match(driver, &container) {
                        continue;
                    }
                    if flat {
                        self.folders(ui, driver, &container, searching, &mut actions);
                    } else {
                        let header =
                            egui::CollapsingHeader::new(RichText::new(&container).strong())
                                .id_salt(("container", &container))
                                .default_open(container == default_open);
                        let header = if searching {
                            header.open(Some(true))
                        } else {
                            header
                        };
                        header.show(ui, |ui| {
                            self.folders(ui, driver, &container, searching, &mut actions)
                        });
                    }
                }
                if self.containers.is_empty() {
                    ui.weak(format!("No {} to show.", explorer.container.to_lowercase()));
                }
            });
        actions
    }

    fn folders(
        &mut self,
        ui: &mut egui::Ui,
        driver: &dyn Driver,
        container: &str,
        searching: bool,
        actions: &mut Vec<Action>,
    ) {
        for kind in driver.explorer().kinds {
            let key = (container.to_string(), kind.id);
            let matches = self.visible(container, kind.id);
            // While searching, a loaded folder with nothing that matches is left out instead of listing "No match".
            if searching
                && matches.is_empty()
                && matches!(self.items.get(&key), Some(Load::Ready(_)))
            {
                continue;
            }
            let title = match self.items.get(&key) {
                Some(Load::Ready(all)) if searching => {
                    format!("{} ({} of {})", kind.label, matches.len(), all.len())
                }
                Some(Load::Ready(all)) => format!("{} ({})", kind.label, all.len()),
                _ => kind.label.to_string(),
            };
            let header = egui::CollapsingHeader::new(RichText::new(title).strong())
                .id_salt(("kind", container, kind.id))
                .default_open(kind.id == "tables");
            let header = if searching {
                header.open(Some(true))
            } else {
                header
            };
            let shown = header.show(ui, |ui| match self.items.get(&key) {
                None => {
                    self.items.insert(key.clone(), Load::Requested);
                    actions.push(Action::Load {
                        container: container.to_string(),
                        kind: kind.id,
                    });
                    ui.weak("loading...");
                }
                Some(Load::Requested) => {
                    ui.weak("loading...");
                }
                Some(Load::Ready(_)) => {
                    if matches.is_empty() {
                        ui.weak(if searching { "No match." } else { "Empty." });
                    }
                    for object in matches.iter().take(MAX_ROWS) {
                        self.row(ui, object, kind, actions);
                    }
                    if matches.len() > MAX_ROWS {
                        ui.weak(format!(
                            "{} more; type in the search box to narrow down.",
                            matches.len() - MAX_ROWS
                        ));
                    }
                }
            });
            // While searching, make sure every folder gets loaded, so the search sees all of them.
            if searching && !self.items.contains_key(&key) {
                self.items.insert(key.clone(), Load::Requested);
                actions.push(Action::Load {
                    container: container.to_string(),
                    kind: kind.id,
                });
            }
            shown.header_response.context_menu(|ui| {
                if ui.button("Show list").clicked() {
                    actions.push(Action::List {
                        container: container.to_string(),
                        kind: kind.id,
                    });
                    ui.close();
                }
                if ui.button("Refresh").clicked() {
                    actions.push(Action::Refresh {
                        container: container.to_string(),
                        kind: kind.id,
                    });
                    ui.close();
                }
            });
        }
    }

    /// While searching: whether a container can still contribute, which is true until every one of its folders
    /// has been loaded and none of them has a match.
    fn container_may_match(&self, driver: &dyn Driver, container: &str) -> bool {
        driver.explorer().kinds.iter().any(|kind| {
            match self.items.get(&(container.to_string(), kind.id)) {
                Some(Load::Ready(_)) => !self.visible(container, kind.id).is_empty(),
                _ => true,
            }
        })
    }

    /// The loaded objects of a folder that match the search box.
    fn visible(&self, container: &str, kind: &'static str) -> Vec<Object> {
        match self.items.get(&(container.to_string(), kind)) {
            Some(Load::Ready(all)) => filter(all, &self.search),
            _ => Vec::new(),
        }
    }

    fn row(
        &mut self,
        ui: &mut egui::Ui,
        object: &Object,
        kind: &ObjectKind,
        actions: &mut Vec<Action>,
    ) {
        let id = (
            object.container.clone(),
            kind.id,
            object.name.clone(),
            object.detail.clone(),
        );
        let selected = self.selected.as_ref() == Some(&id);
        let unsaved = kind.open == Open::Rows
            && self
                .pending
                .iter()
                .any(|(c, n)| *c == object.container && *n == object.name);
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_H), Sense::click());
        if unsaved {
            // The same yellow as an edited cell: this table has changes that are not saved yet.
            ui.painter()
                .rect_filled(rect, 3.0, Color32::from_rgb(138, 109, 47));
        } else if selected {
            ui.painter().rect_filled(
                rect,
                3.0,
                ui.visuals().selection.bg_fill.gamma_multiply(0.35),
            );
        } else if response.hovered() {
            ui.painter()
                .rect_filled(rect, 3.0, ui.visuals().faint_bg_color);
        }
        icon(
            ui.painter(),
            rect.left_center() + egui::vec2(11.0, 0.0),
            kind.icon,
        );
        let max_chars = ((rect.width() - 28.0) / CHAR_W) as usize;
        ui.painter().with_clip_rect(rect).text(
            rect.left_center() + egui::vec2(24.0, 0.0),
            Align2::LEFT_CENTER,
            fit(&object.name, max_chars),
            FontId::proportional(13.0),
            ui.visuals().text_color(),
        );
        let tip = if unsaved {
            format!("{}\nhas unsaved changes (Ctrl+S saves them)", object.name)
        } else if object.detail.is_empty() && object.info.is_empty() {
            object.name.clone()
        } else if kind.icon == Icon::Function {
            format!("{}({})\n{}", object.name, object.detail, object.info)
        } else {
            format!("{}\n{}", object.name, object.info)
        };
        let response = response.on_hover_text(tip);
        if response.clicked() {
            self.selected = Some(id);
        }
        if response.double_clicked() {
            actions.push(match kind.open {
                Open::Rows => Action::OpenRows(object.clone()),
                Open::Definition => Action::Definition(object.clone()),
            });
        }
        response.context_menu(|ui| {
            if kind.open == Open::Rows && ui.button("Open").clicked() {
                actions.push(Action::OpenRows(object.clone()));
                ui.close();
            }
            if kind.has_definition && ui.button("Show definition").clicked() {
                actions.push(Action::Definition(object.clone()));
                ui.close();
            }
            if ui.button("Copy name").clicked() {
                ui.ctx().copy_text(object.name.clone());
                ui.close();
            }
            if ui.button("Copy qualified name").clicked() {
                ui.ctx().copy_text(format!(
                    "{}.{}",
                    dibi_db::quote_ident(&object.container),
                    dibi_db::quote_ident(&object.name)
                ));
                ui.close();
            }
        });
    }
}

/// Objects whose name contains every word of the search, ignoring case.
pub fn filter(all: &[Object], search: &str) -> Vec<Object> {
    let words: Vec<String> = search.split_whitespace().map(str::to_lowercase).collect();
    all.iter()
        .filter(|o| {
            let name = o.name.to_lowercase();
            words.iter().all(|w| name.contains(w))
        })
        .cloned()
        .collect()
}

/// A name cut to `max` characters with the middle replaced by `…`, so both the start and the end stay readable
/// (`b_refresh_…t_authreset`).
pub fn fit(text: &str, max: usize) -> Cow<'_, str> {
    let chars: Vec<char> = text.chars().collect();
    let max = max.max(3);
    if chars.len() <= max {
        return Cow::Borrowed(text);
    }
    let keep = max - 1;
    let head = keep - keep / 2;
    let tail = keep / 2;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(&chars[chars.len() - tail..]);
    Cow::Owned(out)
}

/// The icon in front of an object, drawn with the painter.
fn icon(painter: &egui::Painter, center: egui::Pos2, icon: Icon) {
    match icon {
        Icon::Table | Icon::View => {
            let color = if icon == Icon::Table {
                Color32::from_rgb(70, 130, 190)
            } else {
                Color32::from_rgb(90, 160, 150)
            };
            let r = egui::Rect::from_center_size(center, egui::vec2(13.0, 11.0));
            painter.rect_filled(r, 2.0, color);
            let line = Stroke::new(1.0, Color32::from_white_alpha(170));
            painter.line_segment([r.left_center(), r.right_center()], line);
            painter.line_segment([r.center_top(), r.center_bottom()], line);
        }
        Icon::Function => {
            let r = egui::Rect::from_center_size(center, egui::vec2(14.0, 14.0));
            painter.rect_filled(r, 3.0, Color32::from_rgb(190, 110, 40));
            painter.text(
                center,
                Align2::CENTER_CENTER,
                "{}",
                FontId::monospace(9.0),
                Color32::WHITE,
            );
        }
        Icon::Other => {
            painter.circle_filled(center, 5.0, Color32::from_rgb(120, 120, 126));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(name: &str) -> Object {
        Object {
            container: "doc".into(),
            kind: "tables",
            name: name.into(),
            detail: String::new(),
            info: String::new(),
        }
    }

    #[test]
    fn a_refresh_also_ends_a_wait_for_an_answer_that_never_came() {
        let mut explorer = Explorer::new(vec!["a".into()], vec![], "db".into());
        explorer
            .items
            .insert(("a".into(), "tables"), Load::Requested);
        explorer.refresh(vec!["a".into()], vec![]);
        assert!(
            !explorer.items.contains_key(&("a".to_string(), "tables")),
            "a folder stuck on 'loading' must load again"
        );
    }

    #[test]
    fn a_refresh_forgets_every_folder_but_keeps_what_the_user_set() {
        let driver = dibi_db::drivers()[0];
        let mut explorer = Explorer::new(vec!["a".into()], vec![], "db".into());
        explorer.search = "orders".into();
        explorer.set_objects("a".into(), "tables", vec![], driver);
        assert!(explorer.objects("a", "tables").is_some());
        explorer.refresh(
            vec!["a".into(), "b".into()],
            vec!["db".into(), "other".into()],
        );
        assert!(
            explorer.objects("a", "tables").is_none(),
            "the folder loads again"
        );
        assert_eq!(explorer.containers, ["a", "b"], "the new schema is listed");
        assert_eq!(explorer.databases, ["db", "other"]);
        assert_eq!(explorer.search, "orders");
        assert_eq!(explorer.database, "db");
    }

    #[test]
    fn long_names_keep_their_start_and_their_end() {
        assert_eq!(
            fit("b_refresh_token_authreset", 22),
            "b_refresh_t…_authreset"
        );
        assert_eq!(fit("short", 22), "short");
        assert_eq!(fit("exactly_ten", 11), "exactly_ten");
        let cut = fit("abcdefghijklmnopqrstuvwxyz", 10);
        assert_eq!(cut.chars().count(), 10);
        assert!(cut.starts_with("abcde") && cut.ends_with("wxyz") && cut.contains('…'));
    }

    #[test]
    fn fitting_never_splits_a_character_or_panics_on_tiny_widths() {
        assert_eq!(fit("日本語のテーブル名前", 5).chars().count(), 5);
        assert!(fit("anything long enough", 0).chars().count() <= 3);
        assert_eq!(fit("", 5), "");
    }

    #[test]
    fn search_needs_every_word_in_the_name_and_ignores_case() {
        let all = vec![obj("User_Roles"), obj("user_profiles"), obj("audit_logs")];
        assert_eq!(filter(&all, "").len(), 3);
        assert_eq!(filter(&all, "USER").len(), 2);
        assert_eq!(filter(&all, "user role").len(), 1);
        assert_eq!(filter(&all, "role user").len(), 1, "order does not matter");
        assert!(filter(&all, "nope").is_empty());
    }
}
