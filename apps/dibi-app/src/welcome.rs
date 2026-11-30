//! The screen shown before a connection is open: the brand on the left, the saved connections on the
//! right with a search box, and a way to make a new one. Modelled on TablePlus's launcher, drawn with
//! the painter so it adds no image assets to the binary.

use dibi_db::Dialect;
use eframe::egui::{self, Align2, Color32, FontId, Sense, Stroke};

use crate::config::{Saved, Store};

/// What the user asked for on the connection list; the launcher decides how to carry it out.
pub enum ListAction {
    /// Connect to the saved connection with this index (into the full list, not the filtered one).
    Connect(usize),
    Edit(usize),
    Duplicate(usize),
    Delete(usize),
    /// Move the connection with this index into a group ("" for none).
    Move(usize, String),
    /// Ask for a name and create a group; with a connection index, move that connection into it.
    NewGroup(Option<usize>),
    RenameGroup(String),
    DeleteGroup(String),
    /// Open the database picker.
    New,
    Import,
}

#[derive(Default)]
pub struct ListState {
    pub search: String,
    /// Index into the full list of the highlighted connection.
    pub selected: Option<usize>,
    /// Whether the search box is open (it is a magnifying glass until clicked) and whether it should
    /// take the keyboard focus on the next frame.
    pub search_open: bool,
    pub focus_search: bool,
}

/// What the user chose in the database picker.
pub enum PickAction {
    Cancel,
    Import,
    NewGroup,
    Create(Dialect),
}

pub struct PickState {
    pub search: String,
    pub selected: Dialect,
}

impl Default for PickState {
    fn default() -> Self {
        Self {
            search: String::new(),
            selected: Dialect::Postgres,
        }
    }
}

/// The drivers that are compiled in, each with its one-line note, in the order the picker shows them.
pub fn driver_list() -> Vec<(Dialect, &'static str)> {
    dibi_db::drivers()
        .into_iter()
        .map(|d| (d.dialect(), d.note()))
        .collect()
}

/// Two letters and a colour for a driver, shown in the round badge. They come from the driver itself.
pub fn badge(dialect: Dialect) -> (&'static str, Color32) {
    match dibi_db::for_dialect(dialect) {
        Some(driver) => {
            let (letters, [r, g, b]) = driver.badge();
            (letters, Color32::from_rgb(r, g, b))
        }
        None => ("??", Color32::GRAY),
    }
}

pub fn driver_name(dialect: Dialect) -> &'static str {
    dibi_db::for_dialect(dialect).map_or("unknown", |d| d.name())
}

/// `user@host:port/database`, the second line of a connection row.
pub fn subtitle(saved: &Saved) -> String {
    let user = if saved.user.is_empty() {
        String::new()
    } else {
        format!("{}@", saved.user)
    };
    let database = if saved.database.is_empty() {
        String::new()
    } else {
        format!("/{}", saved.database)
    };
    format!("{user}{}:{}{database}", saved.host, saved.port)
}

/// Whether a connection matches what was typed in the search box: every word must appear in the name,
/// host, user, database or driver, in any order and any case.
pub fn matches_query(saved: &Saved, query: &str) -> bool {
    let haystack = format!(
        "{} {} {} {} {}",
        saved.name,
        saved.host,
        saved.user,
        saved.database,
        driver_name(saved.dialect)
    )
    .to_lowercase();
    query
        .split_whitespace()
        .all(|word| haystack.contains(&word.to_lowercase()))
}

/// The mark: a sun. "DiBi" is the Japanese reading of "light", the point of the tool.
fn logo(painter: &egui::Painter, center: egui::Pos2, radius: f32, color: Color32) {
    painter.circle_filled(center, radius, color);
    for i in 0..8 {
        let angle = i as f32 * std::f32::consts::TAU / 8.0;
        let dir = egui::vec2(angle.cos(), angle.sin());
        painter.line_segment(
            [center + dir * radius * 1.35, center + dir * radius * 1.8],
            Stroke::new(radius * 0.18, color),
        );
    }
}

/// The middle of the launcher: the mark, the name and what to do next, centred in the space it has
/// both ways. The height and the width of the button row are measured on the first frame and used
/// from the second (`request_repaint` once), so nothing here guesses a size.
pub fn start(ui: &mut egui::Ui, busy: bool, notice: Option<(bool, &str)>) -> Option<ListAction> {
    let mut action = None;
    let height_id = ui.scope_id().with("start-height");
    let row_id = ui.scope_id().with("start-buttons-width");
    let known: f32 = ui.data(|d| d.get_temp(height_id)).unwrap_or(320.0);
    ui.add_space(((ui.available_height() - known) / 2.0).max(0.0));
    let top = ui.cursor().top();

    ui.vertical_centered(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(100.0, 100.0), Sense::hover());
        logo(ui.painter(), rect.center(), 26.0, ui.visuals().selection.bg_fill);
        ui.add_space(10.0);
        ui.label(egui::RichText::new("DiBi").size(24.0).strong());
        ui.label(egui::RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).weak());
        ui.add_space(36.0);
        ui.label(egui::RichText::new("Connect to a database").size(20.0).strong());
        ui.add_space(6.0);
        ui.weak("Create a connection, or import ones you already have (connection URLs or a DiBi file).");
        ui.add_space(18.0);
    });

    let row_width: f32 = ui.data(|d| d.get_temp(row_id)).unwrap_or(250.0);
    ui.horizontal(|ui| {
        ui.add_space(((ui.available_width() - row_width) / 2.0).max(0.0));
        let from = ui.cursor().left();
        if ui.button("+  New connection").clicked() {
            action = Some(ListAction::New);
        }
        if ui.button("Import").clicked() {
            action = Some(ListAction::Import);
        }
        let measured = ui.min_rect().right() - from;
        if (measured - row_width).abs() > 1.0 {
            ui.data_mut(|d| d.insert_temp(row_id, measured));
            ui.request_repaint();
        }
    });

    ui.vertical_centered(|ui| {
        if busy {
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.add_space(ui.available_width() / 2.0 - 52.0);
                ui.spinner();
                ui.label("Connecting");
            });
        }
        if let Some((is_error, text)) = notice {
            ui.add_space(12.0);
            let color = if is_error {
                Color32::LIGHT_RED
            } else {
                ui.visuals().weak_text_color()
            };
            ui.colored_label(color, text);
        }
    });

    let used = ui.cursor().top() - top;
    if (used - known).abs() > 1.0 {
        ui.data_mut(|d| d.insert_temp(height_id, used));
        ui.request_repaint();
    }
    action
}

/// A magnifying glass, drawn so it needs no icon font.
fn magnifier(painter: &egui::Painter, center: egui::Pos2, color: Color32) {
    let lens = center - egui::vec2(1.5, 1.5);
    let stroke = Stroke::new(1.5, color);
    painter.circle_stroke(lens, 5.0, stroke);
    painter.line_segment(
        [lens + egui::vec2(3.6, 3.6), lens + egui::vec2(7.5, 7.5)],
        stroke,
    );
}

/// The search control next to the traffic lights: a magnifying glass that opens into a text box. What is
/// typed filters the connection list below as you type. Escape clears it, and it folds back when empty.
fn search_control(ui: &mut egui::Ui, state: &mut ListState) {
    if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
        state.search_open = true;
        state.focus_search = true;
    }
    if !state.search_open {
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
        magnifier(ui.painter(), rect.center(), color);
        let response = response.on_hover_text("Search connections (Ctrl+F)");
        if response.clicked() {
            state.search_open = true;
            state.focus_search = true;
        }
        return;
    }
    let edit = ui.add(
        egui::TextEdit::singleline(&mut state.search)
            .hint_text("Search connections")
            .desired_width(ui.available_width()),
    );
    if state.focus_search {
        edit.request_focus();
        state.focus_search = false;
    }
    // Down from the search box moves into the list, so the keyboard alone can pick a connection.
    if edit.has_focus() && ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
        edit.surrender_focus();
    }
    if edit.lost_focus() {
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            state.search.clear();
        }
        if state.search.is_empty() {
            state.search_open = false;
        }
    }
}

/// The sidebar: the search control beside the traffic lights, then the saved connections (grouped when
/// there are groups). `keyboard` is false while a form is open, so arrows and Enter there never connect to
/// something by accident.
///
/// `active` is the open connection's name once one is open: the sidebar is then the workspace's way to move
/// between databases. Each connection is one line, the open one is marked, a
/// double-click switches to another, and the only thing its menu offers is that switch (editing and deleting
/// stay on the launcher, where the form is).
pub fn sidebar(
    ui: &mut egui::Ui,
    store: &Store,
    state: &mut ListState,
    busy: bool,
    keyboard: bool,
    open: &mut bool,
    active: Option<&str>,
) -> Option<ListAction> {
    let mut action = None;
    // The top of the sidebar is the left end of the title bar: the traffic lights sit on it.
    let panel = ui.max_rect();
    crate::titlebar::drag_region(
        ui,
        egui::Rect::from_min_size(
            panel.min,
            egui::vec2(panel.width(), crate::titlebar::HEIGHT),
        ),
    );
    let header = egui::Rect::from_min_max(
        egui::pos2(panel.min.x + crate::titlebar::LIGHTS, panel.min.y),
        egui::pos2(panel.max.x - 10.0, panel.min.y + crate::titlebar::HEIGHT),
    );
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(header)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            if crate::titlebar::sidebar_toggle(ui, true) {
                *open = false;
            }
            search_control(ui, state);
        },
    );

    let body = egui::Rect::from_min_max(
        egui::pos2(
            panel.min.x + 8.0,
            panel.min.y + crate::titlebar::HEIGHT + 4.0,
        ),
        egui::pos2(panel.max.x - 8.0, panel.max.y),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| {
        ui.add_space(2.0);
        ui.weak("Connections");
        ui.add_space(4.0);
        let saved = &store.connections;
        let groups = store.all_groups();
        // A connection shows if the words match it, or match the name of its group.
        let shows = |i: usize| {
            matches_query(&saved[i], &state.search)
                || (!saved[i].group.is_empty() && matches_group(&saved[i].group, &state.search))
        };
        // In the order they are drawn: what has no group, then each group's members.
        let mut visible: Vec<usize> = (0..saved.len())
            .filter(|&i| shows(i) && saved[i].group.is_empty())
            .collect();
        for group in &groups {
            visible.extend((0..saved.len()).filter(|&i| shows(i) && &saved[i].group == group));
        }
        // The arrows skip what a folded group hides.
        let reachable: Vec<usize> = visible
            .iter()
            .copied()
            .filter(|&i| saved[i].group.is_empty() || group_open(ui, &saved[i].group))
            .collect();
        if state.selected.is_none_or(|s| !reachable.contains(&s)) {
            state.selected = reachable.first().copied();
        }

        if saved.is_empty() && groups.is_empty() {
            ui.add_space(8.0);
            ui.weak("No connections yet.");
            return;
        }
        if visible.is_empty() && !state.search.trim().is_empty() {
            ui.add_space(8.0);
            ui.weak("No connection matches.");
            return;
        }

        // Keyboard: arrows move through what is on screen, Enter connects, Ctrl+N opens the picker.
        if keyboard {
            let typing = ui.memory(|m| m.focused().is_some());
            if let Some(pos) = state
                .selected
                .and_then(|s| reachable.iter().position(|&v| v == s))
            {
                let (down, up) = ui.input(|i| {
                    (
                        i.key_pressed(egui::Key::ArrowDown),
                        i.key_pressed(egui::Key::ArrowUp),
                    )
                });
                if down && pos + 1 < reachable.len() {
                    state.selected = Some(reachable[pos + 1]);
                }
                if up && pos > 0 {
                    state.selected = Some(reachable[pos - 1]);
                }
                if !busy && !typing && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    action = Some(ListAction::Connect(reachable[pos]));
                }
            }
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::N)) {
                action = Some(ListAction::New);
            }
        }

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mode = match active {
                    Some(name) => Mode::Workspace(name),
                    None => Mode::Launcher,
                };
                // What has no group first, then each group under a quiet header row. All
                // rows are the same height and start at the same edge, grouped or not.
                for &index in visible.iter().filter(|&&i| saved[i].group.is_empty()) {
                    row(ui, store, &groups, index, mode, state, busy, &mut action);
                }
                for group in &groups {
                    let members: Vec<usize> = visible
                        .iter()
                        .copied()
                        .filter(|&i| &saved[i].group == group)
                        .collect();
                    // Empty groups are only worth showing where a connection can be moved into them.
                    if members.is_empty()
                        && (!state.search.trim().is_empty() || matches!(mode, Mode::Workspace(_)))
                    {
                        continue;
                    }
                    let open = group_header(ui, group, members.len(), mode, &mut action);
                    if !open {
                        continue;
                    }
                    if members.is_empty() {
                        ui.horizontal(|ui| {
                            ui.add_space(12.0);
                            ui.weak("Empty. Move a connection here from its menu.");
                        });
                    }
                    for &index in &members {
                        row(ui, store, &groups, index, mode, state, busy, &mut action);
                    }
                }
            });
    });
    action
}

/// Where the list is drawn: on the launcher (click selects, double-click or Enter connects, the menu
/// manages the connection), or beside an open connection (its name; a double-click switches to another).
#[derive(Clone, Copy)]
enum Mode<'a> {
    Launcher,
    Workspace(&'a str),
}

/// Where a group's folded state is kept (in egui's memory, for the session and across restarts).
fn group_id(group: &str) -> egui::Id {
    egui::Id::NULL.with(("dibi-connection-group", group))
}

fn group_open(ui: &egui::Ui, group: &str) -> bool {
    ui.data_mut(|d| d.get_persisted::<bool>(group_id(group)))
        .unwrap_or(true)
}

/// A group's header row: a chevron, the name, the count at the right.
/// Clicking it folds the group. Returns whether the group is open.
fn group_header(
    ui: &mut egui::Ui,
    group: &str,
    count: usize,
    mode: Mode<'_>,
    action: &mut Option<ListAction>,
) -> bool {
    let id = group_id(group);
    let mut open = group_open(ui, group);
    ui.add_space(4.0);
    let size = egui::vec2(ui.available_width(), 26.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, 6.0, ui.visuals().faint_bg_color);
    }
    let weak = ui.visuals().weak_text_color();
    let painter = ui.painter().with_clip_rect(rect);
    painter.text(
        rect.left_center() + egui::vec2(14.0, 0.0),
        Align2::CENTER_CENTER,
        if open { "\u{25be}" } else { "\u{25b8}" },
        FontId::proportional(12.0),
        weak,
    );
    let count_rect = painter.text(
        egui::pos2(rect.right() - 8.0, rect.center().y),
        Align2::RIGHT_CENTER,
        count.to_string(),
        FontId::proportional(12.0),
        weak,
    );
    let name_clip =
        egui::Rect::from_min_max(rect.min, egui::pos2(count_rect.left() - 8.0, rect.max.y));
    ui.painter().with_clip_rect(name_clip).text(
        egui::pos2(rect.left() + 28.0, rect.center().y),
        Align2::LEFT_CENTER,
        group,
        FontId::proportional(13.0),
        weak,
    );
    if response.clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_persisted(id, open));
    }
    if matches!(mode, Mode::Launcher) {
        response.context_menu(|ui| {
            if ui.button("New group…").clicked() {
                *action = Some(ListAction::NewGroup(None));
                ui.close();
            }
            if ui.button("Rename group").clicked() {
                *action = Some(ListAction::RenameGroup(group.to_string()));
                ui.close();
            }
            if ui.button("Delete group (keeps the connections)").clicked() {
                *action = Some(ListAction::DeleteGroup(group.to_string()));
                ui.close();
            }
        });
    }
    open
}

/// One connection, on one line, the same on the launcher and beside an open
/// connection: the status colour as a bar on the left, a square driver badge, the name, the tag at the
/// right; the address is in the tooltip. The marked row is filled: the selected one on the launcher, the
/// open one in the workspace.
#[allow(clippy::too_many_arguments)]
fn row(
    ui: &mut egui::Ui,
    store: &Store,
    groups: &[String],
    index: usize,
    mode: Mode<'_>,
    state: &mut ListState,
    busy: bool,
    action: &mut Option<ListAction>,
) {
    let item = &store.connections[index];
    let current = matches!(mode, Mode::Workspace(name) if name == item.name);
    let marked = match mode {
        Mode::Launcher => state.selected == Some(index),
        Mode::Workspace(_) => current,
    };
    let size = egui::vec2(ui.available_width(), 30.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let visuals = ui.visuals();
    if marked {
        ui.painter()
            .rect_filled(rect, 6.0, visuals.selection.bg_fill.gamma_multiply(0.35));
    } else if response.hovered() {
        ui.painter().rect_filled(rect, 6.0, visuals.faint_bg_color);
    }
    if let Some([r, g, b]) = item.color.rgb() {
        let bar = egui::Rect::from_min_size(
            rect.left_top() + egui::vec2(0.0, 6.0),
            egui::vec2(3.0, rect.height() - 12.0),
        );
        ui.painter()
            .rect_filled(bar, 1.5, Color32::from_rgb(r, g, b));
    }
    let (letters, color) = badge(item.dialect);
    let square = egui::Rect::from_center_size(
        rect.left_center() + egui::vec2(20.0, 0.0),
        egui::vec2(20.0, 20.0),
    );
    ui.painter().rect_filled(square, 5.0, color);
    ui.painter().text(
        square.center(),
        Align2::CENTER_CENTER,
        letters,
        FontId::proportional(9.5),
        Color32::WHITE,
    );
    // The tag first, at the right edge, so the name is cut before it instead of running under it.
    let mut name_end = rect.right() - 8.0;
    if !item.tag.is_empty() {
        let tag = ui.painter().with_clip_rect(rect).text(
            egui::pos2(rect.right() - 8.0, rect.center().y),
            Align2::RIGHT_CENTER,
            &item.tag,
            FontId::proportional(12.0),
            ui.visuals().weak_text_color(),
        );
        name_end = tag.left() - 8.0;
    }
    let name_clip = egui::Rect::from_min_max(rect.min, egui::pos2(name_end, rect.max.y));
    ui.painter().with_clip_rect(name_clip).text(
        egui::pos2(rect.left() + 38.0, rect.center().y),
        Align2::LEFT_CENTER,
        &item.name,
        FontId::proportional(14.0),
        if marked {
            ui.visuals().strong_text_color()
        } else {
            ui.visuals().text_color()
        },
    );
    let mut tip = subtitle(item);
    if item.ssh.is_some() {
        tip.push_str("  ·  SSH");
    }
    match item.safe_mode {
        crate::config::SafeMode::ReadOnly => tip.push_str("  ·  read-only"),
        crate::config::SafeMode::Confirm => tip.push_str("  ·  confirms changes"),
        crate::config::SafeMode::Silent => {}
    }
    let response = response.on_hover_text(tip);

    match mode {
        Mode::Workspace(_) => {
            if response.double_clicked() && !busy && !current {
                *action = Some(ListAction::Connect(index));
            }
            response.context_menu(|ui| {
                if ui
                    .add_enabled(
                        !busy && !current,
                        egui::Button::new("Switch to this connection"),
                    )
                    .clicked()
                {
                    *action = Some(ListAction::Connect(index));
                    ui.close();
                }
            });
        }
        Mode::Launcher => {
            if response.clicked() {
                state.selected = Some(index);
            }
            if response.double_clicked() && !busy {
                *action = Some(ListAction::Connect(index));
            }
            response.context_menu(|ui| launcher_menu(ui, item, groups, index, busy, action));
        }
    }
}

/// The menu of a connection on the launcher: connect, and everything that manages it.
fn launcher_menu(
    ui: &mut egui::Ui,
    item: &Saved,
    groups: &[String],
    index: usize,
    busy: bool,
    action: &mut Option<ListAction>,
) {
    if ui
        .add_enabled(!busy, egui::Button::new("Connect"))
        .clicked()
    {
        *action = Some(ListAction::Connect(index));
        ui.close();
    }
    if ui.button("Edit").clicked() {
        *action = Some(ListAction::Edit(index));
        ui.close();
    }
    if ui.button("Duplicate").clicked() {
        *action = Some(ListAction::Duplicate(index));
        ui.close();
    }
    ui.menu_button("Move to group", |ui| {
        if ui.button("New group…").clicked() {
            *action = Some(ListAction::NewGroup(Some(index)));
            ui.close();
        }
        if !groups.is_empty() || !item.group.is_empty() {
            ui.separator();
        }
        if !item.group.is_empty() && ui.button("No group").clicked() {
            *action = Some(ListAction::Move(index, String::new()));
            ui.close();
        }
        for g in groups.iter().filter(|g| **g != item.group) {
            if ui.button(g).clicked() {
                *action = Some(ListAction::Move(index, g.clone()));
                ui.close();
            }
        }
    });
    ui.separator();
    if ui.button("Delete").clicked() {
        *action = Some(ListAction::Delete(index));
        ui.close();
    }
}

fn matches_group(group: &str, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    !q.is_empty() && group.to_lowercase().contains(&q)
}

/// The database picker: search, a tile per driver, and the buttons Cancel, Import Connection, New Group and Create.
pub fn picker(ui: &mut egui::Ui, state: &mut PickState) -> Option<PickAction> {
    let mut action = None;
    ui.add_space(14.0);
    ui.heading("Choose a database");
    ui.add_space(8.0);
    let search = ui.add(
        egui::TextEdit::singleline(&mut state.search)
            .hint_text("Search")
            .desired_width(ui.available_width().min(520.0)),
    );
    if !search.has_focus() && state.search.is_empty() {
        search.request_focus();
    }
    ui.add_space(10.0);

    let shown: Vec<(Dialect, &str)> = driver_list()
        .into_iter()
        .filter(|(d, _)| {
            driver_name(*d)
                .to_lowercase()
                .contains(&state.search.trim().to_lowercase())
        })
        .collect();
    if !shown.iter().any(|(d, _)| *d == state.selected)
        && let Some((d, _)) = shown.first()
    {
        state.selected = *d;
    }
    for (dialect, note) in &shown {
        let size = egui::vec2(ui.available_width().min(520.0), 62.0);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let selected = state.selected == *dialect;
        let fill = if selected {
            ui.visuals().selection.bg_fill.gamma_multiply(0.35)
        } else if response.hovered() {
            ui.visuals().faint_bg_color
        } else {
            Color32::TRANSPARENT
        };
        let stroke = if selected {
            Stroke::new(1.5, ui.visuals().selection.bg_fill)
        } else {
            Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color)
        };
        ui.painter()
            .rect(rect, 8.0, fill, stroke, egui::StrokeKind::Inside);
        let (letters, color) = badge(*dialect);
        let center = rect.left_center() + egui::vec2(34.0, 0.0);
        ui.painter().circle_filled(center, 20.0, color);
        ui.painter().text(
            center,
            Align2::CENTER_CENTER,
            letters,
            FontId::proportional(16.0),
            Color32::WHITE,
        );
        ui.painter().text(
            egui::pos2(rect.left() + 68.0, rect.center().y - 10.0),
            Align2::LEFT_CENTER,
            driver_name(*dialect),
            FontId::proportional(15.0),
            ui.visuals().strong_text_color(),
        );
        ui.painter().text(
            egui::pos2(rect.left() + 68.0, rect.center().y + 11.0),
            Align2::LEFT_CENTER,
            *note,
            FontId::proportional(12.0),
            ui.visuals().weak_text_color(),
        );
        if response.clicked() {
            state.selected = *dialect;
        }
        if response.double_clicked() {
            action = Some(PickAction::Create(*dialect));
        }
        ui.add_space(6.0);
    }
    if shown.is_empty() {
        ui.weak("No driver matches.");
    }
    ui.add_space(8.0);
    ui.weak("More databases need a driver; see docs/TODO.md.");
    ui.add_space(16.0);
    ui.horizontal(|ui| {
        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            action = Some(PickAction::Cancel);
        }
        if ui.button("Import Connection").clicked() {
            action = Some(PickAction::Import);
        }
        if ui.button("New Group").clicked() {
            action = Some(PickAction::NewGroup);
        }
        let can_create = shown.iter().any(|(d, _)| *d == state.selected);
        let create = ui.add_enabled(
            can_create,
            egui::Button::new("Create").fill(ui.visuals().selection.bg_fill),
        );
        if create.clicked()
            || (can_create && search.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
        {
            action = Some(PickAction::Create(state.selected));
        }
    });
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(name: &str, dialect: Dialect, host: &str, user: &str, db: &str) -> Saved {
        Saved {
            name: name.into(),
            dialect,
            host: host.into(),
            port: 5432,
            user: user.into(),
            database: db.into(),
            ..Saved::new(dialect)
        }
    }

    #[test]
    fn the_subtitle_shows_where_a_connection_goes() {
        let c = conn("prod", Dialect::CrateDb, "db.example.com", "crate", "doc");
        assert_eq!(subtitle(&c), "crate@db.example.com:5432/doc");
        let bare = conn("x", Dialect::Postgres, "localhost", "", "");
        assert_eq!(subtitle(&bare), "localhost:5432");
    }

    #[test]
    fn search_needs_every_word_in_any_field_and_ignores_case() {
        let c = conn(
            "Office Crate",
            Dialect::CrateDb,
            "10.0.0.7",
            "analyst",
            "doc",
        );
        assert!(matches_query(&c, ""));
        assert!(matches_query(&c, "office"));
        assert!(matches_query(&c, "CRATE 10.0"));
        assert!(matches_query(&c, "cratedb analyst"));
        assert!(!matches_query(&c, "office postgres"));
        assert!(!matches_query(&c, "nope"));
    }

    #[test]
    fn a_group_name_in_the_search_box_matches_its_connections() {
        assert!(matches_group("Production", "prod"));
        assert!(
            !matches_group("Production", ""),
            "an empty search matches by connection, not by group"
        );
        assert!(!matches_group("Production", "staging"));
    }

    #[test]
    fn each_driver_has_its_own_badge() {
        assert_eq!(badge(Dialect::Postgres).0, "Pg");
        assert_eq!(badge(Dialect::CrateDb).0, "Cr");
        assert_ne!(badge(Dialect::Postgres).1, badge(Dialect::CrateDb).1);
    }
}
