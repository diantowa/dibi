use dibi_db::{
    Canceller, Cell, Driver, Identity, Object, Position, Profile, QueryResult, SortKey, TableInfo,
    validate_filter,
};
use eframe::egui::{self, Align, Layout, RichText};

use crate::changes::{self, STAGED};
use crate::config::{SafeMode, Saved};
use crate::connections::{Launcher, Request};
use crate::console::{self, Console};
use crate::details::Details;
use crate::editor;
use crate::explorer::{self, Explorer};
use crate::grid;
use crate::tabs::{Kind, MAX_TABS, Tab, TabSet};
use crate::titlebar;
use crate::welcome;
use crate::worker::{
    Cmd, ConnectionInfo, Event, PageInfo, Purpose, Worker, append_rows, load_rows,
};

enum Status {
    Idle,
    Busy(&'static str),
    Info(String),
    Error(String),
}

/// A connection attempt in flight.
struct Attempt {
    saved: Saved,
    /// Whether a password was sent. Only an attempt without one may open the password prompt.
    had_password: bool,
    /// The password that was sent, kept for the session so a database switch can reconnect.
    password: Option<String>,
    /// Reopening a connection that was lost: the tabs, staged edits and log stay as they are.
    reconnect: bool,
}

struct PasswordPrompt {
    saved: Saved,
    text: String,
    fresh: bool,
    /// Keep the password in the vault once it is typed.
    remember: bool,
}

/// What the panel on the right shows. One at a time, switched from the title bar: the explorer tree, the
/// selected row as a form, or the staged edits as SQL.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Schema,
    Details,
    Changes,
}

/// Something that changes data and is waiting for the user to say yes (safe mode "confirm").
enum Confirm {
    /// A statement typed in the editor of this tab.
    Run { tab: u64, sql: String },
    /// The staged edits of the table page in this tab.
    Commit { tab: u64, page: PageInfo },
}

pub struct DibiApp {
    worker: Worker,
    /// Whether the sidebar (the saved connections, on the launcher and beside an open connection) is shown.
    sidebar_open: bool,
    /// Rows read by one load (a page, or one scroll-driven batch); `None` sizes it by the width of the table.
    rows_per_load: Option<u64>,
    launcher: Launcher,
    connecting: Option<Attempt>,
    password_prompt: Option<PasswordPrompt>,
    connected: bool,
    /// The connection that is open: its safe mode and colour apply to everything done through it.
    active: Option<Saved>,
    info: ConnectionInfo,
    confirm: Option<Confirm>,
    cancel: Option<Canceller>,
    /// The Schema tree, shaped by the connected driver.
    explorer: Explorer,
    /// The open tabs: tables, SQL editors and explorer lists.
    tabs: TabSet,
    /// The window under the tabs: log and structure.
    console: Console,
    /// The selected row as a form, one of the panels on the right.
    details: Details,
    /// The panel on the right, if one is open.
    side: Option<Side>,
    /// The password the open connection was made with, so switching databases can reconnect.
    session_password: Option<String>,
    /// Why the connection is gone, while the workspace is kept on screen so nothing staged is lost.
    lost: Option<String>,
    status: Status,
}

impl DibiApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let ctx = cc.egui_ctx.clone();
        Self {
            worker: Worker::start(move || ctx.request_repaint()),
            launcher: Launcher::default(),
            connecting: None,
            password_prompt: None,
            connected: false,
            active: None,
            info: ConnectionInfo::default(),
            confirm: None,
            cancel: None,
            explorer: Explorer::default(),
            tabs: TabSet::new(),
            console: Console::default(),
            details: Details::default(),
            side: Some(Side::Schema),
            sidebar_open: true,
            rows_per_load: crate::config::load_rows_per_load(),
            session_password: None,
            lost: None,
            status: Status::Idle,
        }
    }

    fn poll(&mut self) {
        while let Ok(event) = self.worker.events.try_recv() {
            match event {
                Event::Connected {
                    containers,
                    databases,
                    cancel,
                    info,
                } => {
                    let attempt = self.connecting.take();
                    let reconnect = attempt.as_ref().is_some_and(|a| a.reconnect);
                    self.session_password = attempt.as_ref().and_then(|a| a.password.clone());
                    self.active = attempt.map(|a| a.saved);
                    if reconnect {
                        // The same server again: the tabs, their staged edits, the log and the tree are still true.
                        // What failed because the connection was gone is not worth showing any more.
                        self.lost = None;
                        self.tabs.clear_errors();
                        // A structure asked for while the connection was down got "not connected", not an answer.
                        self.console.connection_lost();
                        // Folders that were being loaded when the connection dropped would wait forever; the tree
                        // is read again, and the schemas are the server's current ones.
                        self.explorer.refresh(containers, databases);
                    } else {
                        // A new connection, or a switch of database: nothing from before is still true.
                        self.tabs = TabSet::new();
                        self.console.reset();
                        let database = self
                            .active
                            .as_ref()
                            .map(|a| a.database.clone())
                            .unwrap_or_default();
                        self.explorer = Explorer::new(containers, databases, database);
                    }
                    self.info = info;
                    self.password_prompt = None;
                    self.launcher.show_list();
                    self.launcher.notice = None;
                    self.connected = true;
                    self.cancel = Some(cancel);
                    self.status = Status::Info("connected".into());
                }
                Event::Disconnected => {
                    self.connected = false;
                    self.active = None;
                    self.confirm = None;
                    self.cancel = None;
                    self.explorer = Explorer::default();
                    self.session_password = None;
                    self.lost = None;
                    self.tabs = TabSet::new();
                    self.console.reset();
                    self.status = Status::Idle;
                }
                Event::Lost(message) => {
                    // Stay in the workspace: the tabs and what is staged in them are worth more than the connection.
                    // Whatever was being read will never arrive; do not wait for it after reconnecting.
                    self.console.connection_lost();
                    self.lost = Some(message);
                    self.cancel = None;
                    self.confirm = None;
                    self.status = Status::Error("connection lost".into());
                }
                Event::Containers {
                    containers,
                    databases,
                } => {
                    self.explorer.refresh(containers, databases);
                    self.status = Status::Info("explorer refreshed".into());
                }
                Event::Objects {
                    container,
                    kind,
                    items,
                } => {
                    if let Some(driver) = self.driver() {
                        self.explorer.set_objects(container, &kind, items, driver);
                    }
                    if matches!(self.status, Status::Busy(_))
                        && self.tabs.cur.page.is_none()
                        && self.tabs.cur.result.is_none()
                    {
                        self.status = Status::Idle;
                    }
                }
                Event::Definition {
                    object,
                    purpose,
                    text,
                } => match (purpose, text) {
                    (Purpose::Structure, text) => self.console.set_structure(&object, text),
                    // The definition goes into a new query tab, where it can be read, edited and run.
                    (Purpose::NewTab, Ok(text)) => {
                        self.status = if self.tabs.add_query(text).is_some() {
                            Status::Info(format!("definition of {}", object.name))
                        } else {
                            too_many_tabs()
                        };
                    }
                    (Purpose::NewTab, Err(message)) => self.status = Status::Error(message),
                },
                Event::Result {
                    tab,
                    result,
                    page,
                    more,
                } => {
                    let n = result.rows.len();
                    let ms = result.elapsed.as_millis();
                    let capped = if result.truncated { " (truncated)" } else { "" };
                    let rest = if more { ", more available" } else { "" };
                    self.status = Status::Info(format!("{n} rows{capped}{rest} in {ms} ms"));
                    // The tab may have been closed while the statement ran.
                    let Some(t) = self.tabs.by_id(tab) else {
                        continue;
                    };
                    // A different table starts with its own filter text; the same table keeps what is being typed.
                    let same_table = matches!((&t.page, &page), (Some(a), Some(b)) if a.schema == b.schema && a.table == b.table);
                    if !same_table {
                        t.filter_text = page
                            .as_ref()
                            .and_then(|p| p.filter.clone())
                            .unwrap_or_default();
                    }
                    t.result = Some(result);
                    t.page = page;
                    t.more = more;
                    t.error = None;
                    t.edits.clear();
                    t.view.clear_selection();
                }
                Event::Appended {
                    tab,
                    result,
                    more,
                    ceiling,
                } => {
                    let added = result.rows.len();
                    let Some(t) = self.tabs.by_id(tab) else {
                        continue;
                    };
                    if let Some(shown) = t.result.as_mut() {
                        let before = shown.rows.len();
                        shown.rows.extend(result.rows);
                        shown
                            .clipped
                            .extend(result.clipped.into_iter().map(|(r, c)| (r + before, c)));
                        let total = shown.rows.len();
                        self.status = Status::Info(if ceiling {
                            format!(
                                "{total} rows; stopped at the memory limit, narrow the query to see the rest"
                            )
                        } else {
                            format!("{total} rows (+{added})")
                        });
                    }
                    match t.page.as_mut() {
                        // A table: the pager's "end" follows what the batch said.
                        Some(page) => page.at_end = !more,
                        None => t.more = more,
                    }
                    t.error = None;
                }
                Event::Saved { tab, applied } => {
                    self.status = Status::Info(format!("saved {} changes", applied.statements));
                    // Reload the page that was being edited, from its first key, so the view stays put.
                    let rows_per_load = self.rows_per_load;
                    let reload = self.tabs.by_id(tab).and_then(|t| {
                        let page = t.page.clone()?;
                        let position = match key_in(t, &page, false) {
                            Some(key) if page.sort.is_empty() => Position::At(key),
                            _ => Position::Offset(page.offset.unwrap_or(0)),
                        };
                        let base = page.offset.unwrap_or(0);
                        t.edits.clear();
                        Some(page_cmd(tab, &page, position, base, rows_per_load))
                    });
                    if let Some(cmd) = reload {
                        self.status = Status::Busy("loading");
                        self.worker.send(cmd);
                    }
                }
                Event::Failed { tab, message } => {
                    // The statement of this tab failed: say so in the tab, where the work is, and in the status line.
                    if let Some(t) = self.tabs.by_id(tab) {
                        t.error = Some(message.clone());
                        t.more = false;
                    }
                    self.status = Status::Error(message);
                }
                Event::Log(entries) => self.console.push_log(entries),
                Event::Tested(message) => {
                    self.launcher.testing = false;
                    self.launcher.test_result = Some(Ok(message));
                    self.status = Status::Idle;
                }
                Event::Error(message) if self.launcher.testing => {
                    self.launcher.testing = false;
                    self.launcher.test_result = Some(Err(message));
                    self.status = Status::Idle;
                }
                Event::Error(message) => {
                    // A failed attempt to connect: if the server wanted a password that was not sent, ask for it.
                    if let Some(attempt) = self.connecting.take() {
                        if attempt.reconnect {
                            // Still unreachable: stay where we are, with the reason, and let the user try again.
                            self.lost = Some(message.clone());
                            self.status = Status::Error(message);
                            continue;
                        }
                        if self.connected {
                            // Switching database failed after the old connection was already closed.
                            self.connected = false;
                            self.active = None;
                            self.explorer = Explorer::default();
                        }
                        let wants_password = message.to_lowercase().contains("password");
                        if wants_password && !attempt.had_password {
                            self.password_prompt = Some(PasswordPrompt {
                                saved: attempt.saved,
                                text: String::new(),
                                fresh: true,
                                remember: false,
                            });
                            self.status = Status::Idle;
                            continue;
                        }
                    }
                    if !self.connected {
                        self.launcher.notice = Some((true, message.clone()));
                    }
                    self.status = Status::Error(message);
                }
            }
        }
    }

    /// Opens a connection. The password is tried as given; a server that wants one the user has not typed
    /// yet answers with an authentication error, which opens the password prompt (see `poll`).
    fn start_connect(&mut self, saved: Saved, password: Option<String>) {
        self.open_connection(saved, password, false);
    }

    /// Opens the connection that was lost again, with the same settings and password.
    fn reconnect(&mut self) {
        if let Some(saved) = self.active.clone() {
            let password = self.session_password.clone();
            self.open_connection(saved, password, true);
        }
    }

    fn open_connection(&mut self, saved: Saved, password: Option<String>, reconnect: bool) {
        let (profile, ssh) = profile_of(&saved, password.clone());
        self.status = Status::Busy(if reconnect {
            "reconnecting"
        } else {
            "connecting"
        });
        self.connecting = Some(Attempt {
            saved,
            had_password: password.is_some(),
            password,
            reconnect,
        });
        self.password_prompt = None;
        self.worker.send(Cmd::Connect { profile, ssh });
    }

    /// The line at the bottom: ready, busy with a spinner, the last outcome or the last error. `left` is its
    /// inset, wider where the window's rounded corner is under it.
    fn status_bar(&mut self, ui: &mut egui::Ui, left: i8) {
        let frame = egui::Frame::NONE
            .fill(ui.visuals().panel_fill)
            .inner_margin(egui::Margin {
                left,
                right: 12,
                top: 4,
                bottom: 8,
            });
        egui::Panel::bottom("status")
            .frame(frame)
            .show(ui, |ui| match &self.status {
                Status::Idle => {
                    ui.label("Ready");
                }
                Status::Busy(what) => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(14.0));
                        ui.label(*what);
                    });
                }
                Status::Info(text) => {
                    ui.label(text);
                }
                Status::Error(text) => {
                    ui.colored_label(egui::Color32::LIGHT_RED, text);
                }
            });
    }

    /// The sidebar beside an open connection: the saved connections, one line each, the open one marked
    /// (`welcome::sidebar`). Moving between databases happens here.
    fn workspace_sidebar(&mut self, ui: &mut egui::Ui) {
        let busy = self.connecting.is_some() || matches!(self.status, Status::Busy(_));
        let active = self
            .active
            .as_ref()
            .map(|a| a.name.clone())
            .unwrap_or_default();
        let mut open = true;
        let request = egui::Panel::left("connections")
            .default_size(260.0)
            .min_size(200.0)
            .max_size(420.0)
            .frame(egui::Frame::NONE.fill(ui.visuals().panel_fill))
            .show(ui, |ui| {
                self.launcher
                    .workspace_sidebar(ui, busy, &mut open, &active)
            })
            .inner;
        self.sidebar_open = open;
        if let Some(Request::Connect(saved, password)) = request {
            self.switch_connection(saved, password);
        }
    }

    /// Closes this connection and opens another. A new connection starts with fresh tabs (as a database
    /// switch does), so staged edits must be committed or discarded first; nothing is thrown away silently.
    fn switch_connection(&mut self, saved: Saved, password: Option<String>) {
        if self.tabs.any_pending() {
            self.status = Status::Error(
                "commit or discard the pending changes (marked in the tab strip) first".into(),
            );
            self.side = Some(Side::Changes);
            return;
        }
        self.start_connect(saved, password);
    }

    /// The launcher: the saved connections in a sidebar (the traffic lights sit on it, with the search
    /// control beside them), and in the middle the mark and what to do next.
    fn launcher_screen(&mut self, ui: &mut egui::Ui) {
        let busy = self.connecting.is_some();
        let fill = ui.visuals().panel_fill;
        // With nothing saved there is nothing to list: the start panel has the whole window.
        let has_connections = self.launcher.has_connections();
        if has_connections && self.sidebar_open {
            let mut open = true;
            let from_sidebar = egui::Panel::left("connections")
                .default_size(300.0)
                .min_size(240.0)
                .max_size(460.0)
                .frame(egui::Frame::NONE.fill(fill))
                .show(ui, |ui| self.launcher.sidebar(ui, busy, &mut open))
                .inner;
            self.sidebar_open = open;
            if let Some(request) = from_sidebar {
                self.launcher_request(request);
            }
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(fill))
            .show(ui, |ui| {
                let top = ui.max_rect();
                titlebar::drag_region(
                    ui,
                    egui::Rect::from_min_size(top.min, egui::vec2(top.width(), titlebar::HEIGHT)),
                );
                // The sidebar is hidden: its toggle moves here, beside the traffic lights.
                if has_connections && !self.sidebar_open {
                    let at = egui::Rect::from_min_size(
                        egui::pos2(top.min.x + titlebar::LIGHTS, top.min.y),
                        egui::vec2(60.0, titlebar::HEIGHT),
                    );
                    let builder = egui::UiBuilder::new()
                        .max_rect(at)
                        .layout(Layout::left_to_right(Align::Center));
                    ui.scope_builder(builder, |ui| {
                        if titlebar::sidebar_toggle(ui, false) {
                            self.sidebar_open = true;
                        }
                    });
                }
                if let Some(request) = self.launcher.show(ui, busy) {
                    self.launcher_request(request);
                }
            });
        self.password_window(ui.ctx());
    }

    fn launcher_request(&mut self, request: Request) {
        match request {
            Request::Connect(saved, password) => {
                self.status = Status::Idle;
                self.start_connect(saved, password);
            }
            Request::Test(saved, password) => {
                self.status = Status::Busy("testing");
                let (profile, ssh) = profile_of(&saved, password);
                self.worker.send(Cmd::Test { profile, ssh });
            }
        }
    }

    /// Asks for a password after the server refused to connect without one.
    fn password_window(&mut self, ctx: &egui::Context) {
        let vault_on = self.launcher.can_save_passwords();
        let Some(prompt) = self.password_prompt.as_mut() else {
            return;
        };
        let mut connect = false;
        let mut cancel = false;
        egui::Window::new("Password")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!("Password for {}", welcome::subtitle(&prompt.saved)));
                ui.add_space(6.0);
                let field = ui.add(
                    egui::TextEdit::singleline(&mut prompt.text)
                        .password(true)
                        .desired_width(280.0),
                );
                if prompt.fresh {
                    field.request_focus();
                    prompt.fresh = false;
                }
                if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    connect = true;
                }
                if vault_on {
                    ui.add_space(4.0);
                    ui.checkbox(&mut prompt.remember, "Save password");
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Connect").clicked() {
                        connect = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if connect {
            let saved = prompt.saved.clone();
            let password = Some(prompt.text.clone());
            if prompt.remember {
                self.launcher.remember_password(&saved.name, &prompt.text);
            }
            self.start_connect(saved, password);
        } else if cancel {
            self.password_prompt = None;
            self.status = Status::Idle;
        }
    }

    /// The driver of the open connection.
    fn driver(&self) -> Option<&'static dyn Driver> {
        self.active
            .as_ref()
            .and_then(|a| dibi_db::for_dialect(a.dialect))
    }

    /// The Schema panel: a tree whose levels come from the driver (see `explorer.rs`).
    fn schema_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.strong("Schema");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .small_button("Refresh")
                    .on_hover_text("Read schemas and tables again (F5)")
                    .clicked()
                {
                    self.refresh_explorer();
                }
            });
        });
        let Some(driver) = self.driver() else { return };
        // Mark the table that has changes waiting to be saved.
        self.explorer.pending = self.tabs.pending_tables();
        for action in self.explorer.show(ui, driver) {
            self.explorer_action(action, driver);
        }
    }

    fn explorer_action(&mut self, action: explorer::Action, driver: &'static dyn Driver) {
        use explorer::Action;
        match action {
            Action::Load { container, kind } => {
                self.worker.send(Cmd::Objects {
                    container,
                    kind: kind.to_string(),
                });
            }
            Action::Refresh { container, kind } => {
                self.explorer.forget(&container, kind);
            }
            Action::OpenRows(object) => {
                let writable = driver.kind(object.kind).is_none_or(|k| k.writable);
                self.open_table(object, writable);
            }
            Action::Definition(object) => {
                self.status = Status::Busy("reading definition");
                self.worker.send(Cmd::Definition {
                    object,
                    purpose: Purpose::NewTab,
                });
            }
            Action::List { container, kind } => self.show_list(driver, &container, kind),
            Action::SwitchDatabase(name) => self.switch_database(name),
        }
    }

    /// Browses a table's rows (or a view's) in its own tab; a table that is open already is brought forward.
    fn open_table(&mut self, object: Object, writable: bool) {
        match self.tabs.open_table(object.clone(), writable) {
            None => self.status = too_many_tabs(),
            Some((_, false)) => {}
            Some((tab, true)) => {
                self.status = Status::Busy("loading");
                self.worker.send(Cmd::Page {
                    tab,
                    schema: object.container,
                    table: object.name,
                    position: Position::First,
                    columns: None,
                    filter: None,
                    writable,
                    sort: Vec::new(),
                    base: 0,
                    append: false,
                    limit: self.rows_per_load,
                });
            }
        }
    }

    /// A folder of the explorer as a table in the grid: name, container, type, arguments, details.
    fn show_list(&mut self, driver: &dyn Driver, container: &str, kind: &'static str) {
        let Some(objects) = self.explorer.objects(container, kind) else {
            self.status =
                Status::Info("that folder is still loading; open it and try again".into());
            return;
        };
        let label = driver.kind(kind).map_or(kind, |k| k.label);
        let result = QueryResult {
            columns: ["name", "container", "kind", "arguments", "details"]
                .map(String::from)
                .to_vec(),
            rows: objects
                .iter()
                .map(|o| {
                    [
                        &o.name,
                        &o.container,
                        &label.to_string(),
                        &o.detail,
                        &o.info,
                    ]
                    .map(|c| Some(c.clone()))
                    .to_vec()
                })
                .collect(),
            ..QueryResult::default()
        };
        let count = result.rows.len();
        if self
            .tabs
            .open_list(container, kind, format!("{label} ({container})"))
            .is_none()
        {
            self.status = too_many_tabs();
            return;
        }
        self.status = Status::Info(format!("{count} {}", label.to_lowercase()));
        let t = &mut self.tabs.cur;
        t.result = Some(result);
        t.page = None;
        t.more = false;
        t.error = None;
        t.edits.clear();
        t.view.clear_selection();
    }

    /// Reconnects to another database on the same server, with the same settings and password.
    fn switch_database(&mut self, name: String) {
        if self.tabs.any_pending() {
            self.status = Status::Error(
                "commit or discard the pending changes (marked in the tab strip) first".into(),
            );
            return;
        }
        let Some(mut saved) = self.active.clone() else {
            return;
        };
        saved.database = name;
        let password = self.session_password.clone();
        self.start_connect(saved, password);
    }

    /// Keys that work anywhere in an open connection.
    fn shortcuts(&mut self, ui: &mut egui::Ui) {
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::J)) {
            self.console.open = !self.console.open;
        }
        if ui.input_mut(|i| {
            i.consume_key(
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                egui::Key::D,
            )
        }) {
            self.toggle_side(Side::Details);
        }
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F5)) {
            self.refresh_explorer();
        }
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::T)) {
            self.new_query_tab(String::new());
        }
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::W)) {
            self.close_tab(self.tabs.index());
        }
    }

    /// Reads the schemas and folders again, so tables created since connecting show up (F5).
    fn refresh_explorer(&mut self) {
        if self.connected && self.lost.is_none() {
            self.worker.send(Cmd::Refresh);
        }
    }

    /// A new SQL Query tab, on screen.
    fn new_query_tab(&mut self, sql: String) {
        if self.tabs.add_query(sql).is_none() {
            self.status = too_many_tabs();
        }
    }

    fn close_tab(&mut self, index: usize) {
        if let Err(reason) = self.tabs.close(index) {
            self.status = Status::Error(reason.into());
        }
    }

    /// Opens a panel on the right, or closes it when it is the one on screen.
    fn toggle_side(&mut self, side: Side) {
        self.side = if self.side == Some(side) {
            None
        } else {
            Some(side)
        };
    }

    /// The title bar of an open connection: the tabs of the work area on the left, the panels on
    /// the right. With the sidebar hidden, its toggle moves here, after the traffic lights.
    fn top_bar(&mut self, ui: &mut egui::Ui) {
        self.shortcuts(ui);
        let inset = if self.sidebar_open {
            6.0
        } else {
            titlebar::LIGHTS
        };
        titlebar::bar(ui, "toolbar", inset, |ui| {
            if !self.sidebar_open && titlebar::sidebar_toggle(ui, false) {
                self.sidebar_open = true;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.side_buttons(ui);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    self.tab_strip(ui)
                });
            });
        });
    }

    /// Console, Changes, Details, Schema: right to left, so Schema is the first one reading across.
    fn side_buttons(&mut self, ui: &mut egui::Ui) {
        if ui
            .selectable_label(self.console.open, "Console")
            .on_hover_text("Log of every statement, and the structure of the table (Ctrl+J)")
            .clicked()
        {
            self.console.open = !self.console.open;
        }
        ui.separator();
        let pending = self.tabs.pending_total();
        let changes = if pending > 0 {
            RichText::new(format!("Changes ({pending})")).color(STAGED)
        } else {
            RichText::new("Changes")
        };
        let buttons = [
            (
                Side::Changes,
                changes,
                "Staged edits, as the SQL Commit will send",
            ),
            (
                Side::Details,
                RichText::new("Details"),
                "The selected row as a form (Ctrl+Shift+D)",
            ),
            (
                Side::Schema,
                RichText::new("Schema"),
                "Schemas, tables, views and the rest (F5 reads them again)",
            ),
        ];
        for (side, text, tip) in buttons {
            if ui
                .selectable_label(self.side == Some(side), text)
                .on_hover_text(tip)
                .clicked()
            {
                self.toggle_side(side);
            }
        }
    }

    /// One tab per open table, query or list; a yellow dot marks staged edits.
    fn tab_strip(&mut self, ui: &mut egui::Ui) {
        let mut select = None;
        let mut close = None;
        let mut others = None;
        let mut add = false;
        egui::ScrollArea::horizontal()
            .id_salt("tab_scroll")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for i in 0..self.tabs.len() {
                        let tab = self.tabs.get(i);
                        let text = if tab.edits.pending() > 0 {
                            RichText::new(format!("\u{2022} {}", tab.title)).color(STAGED)
                        } else {
                            RichText::new(&tab.title)
                        };
                        let label = ui.selectable_label(i == self.tabs.index(), text);
                        let label = match tab.table() {
                            Some(o) => label.on_hover_text(format!("{}.{}", o.container, o.name)),
                            None => label,
                        };
                        if label.clicked() {
                            select = Some(i);
                        }
                        if label.middle_clicked() {
                            close = Some(i);
                        }
                        label.context_menu(|ui| {
                            if ui.button("Close").clicked() {
                                close = Some(i);
                                ui.close();
                            }
                            if ui.button("Close others").clicked() {
                                others = Some(i);
                                ui.close();
                            }
                        });
                        if ui
                            .add(egui::Button::new("\u{00d7}").small().frame(false))
                            .on_hover_text("Close (Ctrl+W)")
                            .clicked()
                        {
                            close = Some(i);
                        }
                        ui.add_space(4.0);
                    }
                    if ui
                        .add(egui::Button::new("+").frame(false))
                        .on_hover_text("A new query tab (Ctrl+T)")
                        .clicked()
                    {
                        add = true;
                    }
                });
            });
        if let Some(i) = select {
            self.tabs.select(i);
        }
        if let Some(i) = others {
            self.tabs.close_others(i);
        }
        if let Some(i) = close {
            self.close_tab(i);
        }
        if add {
            self.new_query_tab(String::new());
        }
    }

    /// The editor above the result of a query tab.
    fn query_panel(&mut self, ui: &mut egui::Ui) {
        let busy = matches!(self.status, Status::Busy(_));
        let mut action = None;
        egui::Panel::top("editor")
            .resizable(true)
            .default_size(200.0)
            .min_size(90.0)
            .show(ui, |ui| {
                action = editor::show(ui, &mut self.tabs.cur, self.console.highlight, busy);
            });
        match action {
            Some(editor::Action::Cancel) => {
                if let Some(token) = self.cancel.clone() {
                    self.worker.cancel(token);
                }
            }
            Some(run) if !busy => {
                let tab = &self.tabs.cur;
                let all = run == editor::Action::RunAll;
                let sql = editor::text_to_run(&tab.sql, tab.cursor, all);
                self.run_editor(sql);
            }
            _ => {}
        }
    }

    /// The window under the work area (see `console.rs`).
    fn console_panel(&mut self, ui: &mut egui::Ui) {
        // A panel is as tall as what it holds, and its size is remembered: without this, a page with little in it
        // (a spinner while the structure loads) would shrink the console for good.
        ui.set_min_height(ui.available_height());
        let cx = console::Context {
            table: self.tabs.cur.table(),
        };
        let actions = self.console.show(ui, &cx);
        for action in actions {
            match action {
                console::Action::ClearLog => self.console.clear_log(),
                console::Action::ReadStructure(object) => self.worker.send(Cmd::Definition {
                    object,
                    purpose: Purpose::Structure,
                }),
                console::Action::OpenQuery(text) => self.new_query_tab(text),
            }
        }
    }

    /// The Changes panel (see `changes.rs`): the staged edits of this tab as SQL, Commit and Discard, and the
    /// other tabs that have edits waiting.
    fn changes_panel(&mut self, ui: &mut egui::Ui) {
        let busy = matches!(self.status, Status::Busy(_));
        let read_only = self.safe_mode() == SafeMode::ReadOnly;
        let tab = &self.tabs.cur;
        let pending = tab.edits.pending();
        let cx = changes::Context {
            changes: tab
                .page
                .as_ref()
                .filter(|p| p.writable)
                .map(|p| preview_of(tab, p)),
            pending,
            can_commit: pending > 0 && !busy && !read_only,
            others: self.tabs.pending_elsewhere(),
            highlight: self.console.highlight,
        };
        for action in changes::show(ui, &cx) {
            match action {
                changes::Action::Commit => {
                    if let Some(page) = self.tabs.cur.page.clone() {
                        self.commit(&page);
                    }
                }
                changes::Action::Discard => self.tabs.cur.edits.clear(),
                changes::Action::Select(i) => self.tabs.select(i),
            }
        }
    }

    /// What failed in the tab, under the editor or above the grid, until something succeeds.
    fn error_bar(&mut self, ui: &mut egui::Ui) {
        let Some(message) = self.tabs.cur.error.clone() else {
            return;
        };
        let mut dismiss = false;
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(egui::Color32::LIGHT_RED, message);
            if ui.small_button("Dismiss").clicked() {
                dismiss = true;
            }
        });
        if dismiss {
            self.tabs.cur.error = None;
        }
    }

    /// What the grid, and the Details panel, may do with the result on screen.
    fn grid_mode(&self, info: &TableInfo) -> grid::Mode {
        let read_only = self.safe_mode() == SafeMode::ReadOnly;
        let page = self.tabs.cur.page.as_ref();
        let reason = if read_only {
            "this connection is read-only"
        } else if page.is_none() {
            "a query result, not a table"
        } else if page.is_some_and(|p| !p.writable) {
            "a view or foreign table cannot be edited"
        } else if info.identity == Identity::None {
            "this table has no primary key, so existing rows cannot be edited"
        } else {
            ""
        };
        grid::Mode {
            rows_editable: page.is_some() && info.identity != Identity::None && !read_only,
            inserts_allowed: page.is_some_and(|p| p.writable) && !read_only,
            filterable: page.is_some(),
            reason,
        }
    }

    /// The right-hand panel: the selected row's fields as a form.
    fn details_panel(&mut self, ui: &mut egui::Ui) {
        let none = TableInfo::default();
        let info: &TableInfo = self.tabs.cur.page.as_ref().map_or(&none, |p| &*p.info);
        let mode = self.grid_mode(info);
        match &self.tabs.cur.result {
            Some(result) if !result.columns.is_empty() => {
                self.details.show(
                    ui,
                    result,
                    info,
                    &mut self.tabs.cur.edits,
                    &self.tabs.cur.view,
                    mode,
                );
            }
            _ => {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| ui.weak("No row selected"));
            }
        }
    }

    fn safe_mode(&self) -> SafeMode {
        self.active
            .as_ref()
            .map_or(SafeMode::Silent, |a| a.safe_mode)
    }

    /// Runs the text the editor chose (see `editor::text_to_run`). A statement that changes data is refused on a
    /// read-only connection and needs a yes on a confirming one; plain reads always run.
    fn run_editor(&mut self, sql: String) {
        if sql.trim().is_empty() {
            self.status = Status::Info("nothing to run".into());
            return;
        }
        let tab = self.tabs.cur.id;
        if !dibi_db::is_read_only(&sql) {
            match self.safe_mode() {
                SafeMode::ReadOnly => {
                    self.status =
                        Status::Error("this connection is read-only: only reads can run".into());
                    return;
                }
                SafeMode::Confirm => {
                    self.confirm = Some(Confirm::Run { tab, sql });
                    return;
                }
                SafeMode::Silent => {}
            }
        }
        self.execute(tab, sql);
    }

    fn execute(&mut self, tab: u64, sql: String) {
        self.status = Status::Busy("running");
        if let Some(t) = self.tabs.by_id(tab) {
            t.page = None;
            t.error = None;
        }
        self.worker.send(Cmd::Execute { tab, sql });
    }

    /// "Are you sure?" for a connection in confirm mode, showing exactly what will run.
    fn confirm_window(&mut self, ctx: &egui::Context) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        let text = match &confirm {
            Confirm::Run { sql, .. } => sql.clone(),
            Confirm::Commit { tab, page } => {
                match self.tabs.find(*tab).map(|t| preview_of(t, page)) {
                    Some(Ok(statements)) => statements.join(";\n") + ";",
                    Some(Err(e)) => format!("-- {e}"),
                    None => "-- the tab was closed".to_string(),
                }
            }
        };
        let mut yes = false;
        let mut no = false;
        egui::Window::new("Confirm changes")
            .collapsible(false)
            .resizable(true)
            .default_width(560.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                if let Some(a) = &self.active {
                    ui.label(format!(
                        "{} is set to confirm every change. This will run:",
                        a.name
                    ));
                }
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(&text).monospace()).selectable(true));
                    });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(egui::Button::new("Execute").fill(ui.visuals().selection.bg_fill))
                        .clicked()
                    {
                        yes = true;
                    }
                    if ui.button("Cancel").clicked()
                        || ui.input(|i| i.key_pressed(egui::Key::Escape))
                    {
                        no = true;
                    }
                });
            });
        if yes {
            match confirm {
                Confirm::Run { tab, sql } => self.execute(tab, sql),
                Confirm::Commit { tab, page } => self.do_commit(tab, &page),
            }
        } else if !no {
            self.confirm = Some(confirm);
        }
    }

    /// Shown while the connection is gone: why, and a button to open it again. The tabs stay as they were.
    fn lost_bar(&mut self, ui: &mut egui::Ui) {
        let Some(reason) = self.lost.clone() else {
            return;
        };
        let reconnecting = self.connecting.is_some();
        let mut reconnect = false;
        let frame = egui::Frame::NONE
            .fill(egui::Color32::from_rgb(122, 38, 38))
            .inner_margin(egui::Margin::symmetric(10, 4));
        egui::Panel::top("lost").frame(frame).show(ui, |ui| {
            ui.horizontal(|ui| {
                let white = egui::Color32::WHITE;
                if reconnecting {
                    ui.spinner();
                    ui.label(RichText::new("Reconnecting").color(white));
                } else {
                    ui.label(
                        RichText::new(format!(
                            "Connection lost: {reason}. Your tabs and unsaved changes are kept."
                        ))
                        .color(white),
                    );
                    if ui.button("Reconnect").clicked() {
                        reconnect = true;
                    }
                }
            });
        });
        if reconnect {
            self.reconnect();
        }
    }

    /// The strip across the top of an open connection: its name, tag and how it is connected, filled with
    /// the connection's status colour so production never looks like a test database.
    fn connection_bar(&mut self, ui: &mut egui::Ui) {
        let Some(active) = self.active.clone() else {
            return;
        };
        let fill = active
            .color
            .rgb()
            .map(|[r, g, b]| egui::Color32::from_rgb(r, g, b));
        let frame = egui::Frame::NONE
            .fill(fill.unwrap_or(ui.visuals().faint_bg_color))
            .inner_margin(egui::Margin::symmetric(10, 3));
        egui::Panel::top("connection").frame(frame).show(ui, |ui| {
            let text = if fill.is_some() {
                egui::Color32::WHITE
            } else {
                ui.visuals().text_color()
            };
            let mut disconnect = false;
            ui.horizontal(|ui| {
                ui.label(RichText::new(&active.name).strong().color(text));
                if !active.tag.is_empty() {
                    ui.label(RichText::new(format!("[{}]", active.tag)).color(text));
                }
                if !active.database.is_empty() {
                    ui.label(RichText::new(&active.database).color(text));
                }
                // The database link is TLS or plain; inside an SSH tunnel plain is still carried encrypted by ssh.
                let mut facts = vec![if self.info.encrypted {
                    "TLS"
                } else if self.info.tunnel {
                    "no TLS"
                } else {
                    "not encrypted"
                }];
                if self.info.tunnel {
                    facts.push("SSH tunnel");
                }
                match active.safe_mode {
                    SafeMode::ReadOnly => facts.push("read-only"),
                    SafeMode::Confirm => facts.push("confirms changes"),
                    SafeMode::Silent => {}
                }
                ui.label(RichText::new(facts.join("  ·  ")).color(text));
                if !self.info.version.is_empty() {
                    ui.label(
                        RichText::new(self.info.version.chars().take(48).collect::<String>())
                            .color(text),
                    );
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    disconnect = ui
                        .small_button("Disconnect")
                        .on_hover_text("Close this connection and go back to the start screen")
                        .clicked();
                });
            });
            if disconnect {
                self.worker.send(Cmd::Disconnect);
            }
        });
    }

    fn blocked_by_pending(&mut self) -> bool {
        if self.tabs.cur.edits.pending() > 0 {
            self.status = Status::Error("commit or discard the pending changes first".into());
            return true;
        }
        false
    }

    /// The primary key values of the first or last row on the page.
    fn key_of(&self, page: &PageInfo, last: bool) -> Option<Vec<Cell>> {
        key_in(&self.tabs.cur, page, last)
    }

    fn first_key(&self, page: &PageInfo) -> Option<Vec<Cell>> {
        self.key_of(page, false)
    }

    /// Asks for another page of the table being shown. The table's columns selection is kept.
    fn go(&mut self, page: &PageInfo, position: Position, base: u64) {
        self.status = Status::Busy("loading");
        self.worker.send(page_cmd(
            self.tabs.cur.id,
            page,
            position,
            base,
            self.rows_per_load,
        ));
    }

    fn pager(&mut self, ui: &mut egui::Ui) {
        let Some(page) = self.tabs.cur.page.clone() else {
            return;
        };
        let rows = self
            .tabs
            .cur
            .result
            .as_ref()
            .map_or(0, |r| r.rows.len() as u64);
        let free = self.tabs.cur.edits.pending() == 0;
        // With a primary key, pages are read by key, which stays fast at any depth; without one,
        // the only option is to skip rows by offset.
        let keyed = !page.info.primary_key.is_empty();
        let sorted = !page.sort.is_empty();
        // A key position only exists for the primary key order, so a sorted page is read by offset.
        let by_key = keyed && !sorted;
        let offset = page.offset.unwrap_or(0);
        let width = page
            .columns
            .as_ref()
            .map_or(page.info.columns.len(), Vec::len);
        let limit = load_rows(self.rows_per_load, width, false);
        // Where "read this page again" goes; also used when the rows-per-load choice changes.
        let reload = match self.first_key(&page) {
            Some(key) if by_key => (Position::At(key), offset),
            _ => (Position::Offset(offset), 0),
        };
        let mut next: Option<(Position, u64)> = None;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(free && !page.at_start, egui::Button::new("First"))
                .clicked()
            {
                next = Some((Position::First, 0));
            }
            if ui
                .add_enabled(free && !page.at_start, egui::Button::new("Prev"))
                .clicked()
            {
                next = if by_key {
                    self.first_key(&page).map(|k| (Position::Before(k), offset))
                } else {
                    Some((Position::Offset(offset.saturating_sub(limit)), 0))
                };
            }
            if ui
                .add_enabled(free && !page.at_end, egui::Button::new("Next"))
                .clicked()
            {
                next = if by_key {
                    self.key_of(&page, true)
                        .map(|k| (Position::After(k), offset + rows))
                } else {
                    Some((Position::Offset(offset + rows), 0))
                };
            }
            let can_last = keyed || sorted || page.total.is_some();
            if ui
                .add_enabled(free && !page.at_end && can_last, egui::Button::new("Last"))
                .clicked()
            {
                next = if keyed || sorted {
                    Some((Position::Last, 0))
                } else {
                    page.total
                        .map(|(t, _)| (Position::Offset(t.saturating_sub(limit)), 0))
                };
            }
            if ui
                .add_enabled(free, egui::Button::new("Reload"))
                .on_hover_text("Read this page again")
                .clicked()
            {
                next = Some(reload.clone());
            }
            if ui
                .add_enabled(!page.at_end, egui::Button::new("Load more"))
                .on_hover_text("Add the next rows below these (scrolling to the end does it too)")
                .clicked()
            {
                self.load_next(true);
            }
            if self.rows_selector(ui) && free {
                next = Some(reload.clone());
            }
            let range = match page.offset {
                Some(o) if rows > 0 => format!("{}–{}", group(o + 1), group(o + rows)),
                Some(_) => "no rows".to_string(),
                None => format!("{} rows", group(rows)),
            };
            match page.total {
                Some((t, exact)) => ui.label(format!(
                    "{range} of {}{}",
                    if exact { "" } else { "~" },
                    group(t)
                )),
                None => ui.label(range),
            };
            ui.separator();
            ui.label(format!("{}.{}", page.schema, page.table));
            if page.info.identity == Identity::None {
                ui.colored_label(egui::Color32::YELLOW, "read-only: no primary key");
            }
            ui.separator();
            let shown = page
                .columns
                .as_ref()
                .map_or(page.info.columns.len(), Vec::len);
            if ui
                .button(format!("Columns ({shown}/{})", page.info.columns.len()))
                .clicked()
            {
                self.tabs.cur.chooser.open = !self.tabs.cur.chooser.open;
                self.tabs.cur.chooser.selected = match &page.columns {
                    Some(c) => c.iter().cloned().collect(),
                    None => page.info.columns.iter().map(|c| c.name.clone()).collect(),
                };
            }
        });
        if let Some((position, base)) = next {
            self.go(&page, position, base);
        }
    }

    /// Pick which columns to read. On a table with hundreds of columns, reading fewer is much cheaper,
    /// because the server and the network only carry what is shown.
    fn column_window(&mut self, ctx: &egui::Context) {
        let Some(page) = self.tabs.cur.page.clone() else {
            self.tabs.cur.chooser.open = false;
            return;
        };
        let mut open = self.tabs.cur.chooser.open;
        let mut apply = false;
        let names: Vec<&str> = page.info.columns.iter().map(|c| c.name.as_str()).collect();
        egui::Window::new("Columns")
            .open(&mut open)
            .default_width(320.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.tabs.cur.chooser.filter)
                            .hint_text("filter"),
                    );
                    if ui.button("All").clicked() {
                        self.tabs.cur.chooser.selected =
                            names.iter().map(|n| n.to_string()).collect();
                    }
                    if ui.button("None").clicked() {
                        self.tabs.cur.chooser.selected.clear();
                    }
                });
                let filter = self.tabs.cur.chooser.filter.to_lowercase();
                let visible: Vec<&str> = names
                    .iter()
                    .copied()
                    .filter(|n| filter.is_empty() || n.to_lowercase().contains(&filter))
                    .collect();
                // Only the rows in view are built, so 900 columns cost the same as 20.
                egui::ScrollArea::vertical().max_height(320.0).show_rows(
                    ui,
                    20.0,
                    visible.len(),
                    |ui, range| {
                        for name in &visible[range] {
                            let mut on = self.tabs.cur.chooser.selected.contains(*name);
                            let key = page.info.primary_key.iter().any(|k| k == name);
                            let label = if key {
                                format!("{name}  (key, always read)")
                            } else {
                                name.to_string()
                            };
                            if ui
                                .add_enabled(!key, egui::Checkbox::new(&mut on, label))
                                .changed()
                            {
                                if on {
                                    self.tabs.cur.chooser.selected.insert(name.to_string());
                                } else {
                                    self.tabs.cur.chooser.selected.remove(*name);
                                }
                            }
                        }
                    },
                );
                ui.separator();
                if ui.button("Apply").clicked() {
                    apply = true;
                }
            });
        self.tabs.cur.chooser.open = open && !apply;
        if apply && self.blocked_by_pending() {
            return;
        }
        if apply {
            let all = self.tabs.cur.chooser.selected.len() >= names.len();
            let columns = (!all).then(|| {
                names
                    .iter()
                    .filter(|n| self.tabs.cur.chooser.selected.contains(**n))
                    .map(|n| n.to_string())
                    .collect()
            });
            let page = PageInfo { columns, ..page };
            self.go(
                &page,
                if page.info.primary_key.is_empty() {
                    Position::Offset(0)
                } else {
                    Position::First
                },
                0,
            );
        }
    }

    /// Commit / Preview SQL / Discard, as in TablePlus.
    fn edit_bar(&mut self, ui: &mut egui::Ui) {
        let Some(page) = self.tabs.cur.page.clone() else {
            return;
        };
        if self.safe_mode() == SafeMode::ReadOnly {
            ui.weak("Read-only connection: editing is off.");
            return;
        }
        if !page.writable {
            ui.weak("A view or foreign table: its rows cannot be edited.");
            return;
        }
        let pending = self.tabs.cur.edits.pending();
        let commit_key = ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S));
        ui.horizontal(|ui| {
            if ui.button("+ Row").clicked()
                && let Some(result) = &self.tabs.cur.result
            {
                let row = self
                    .tabs
                    .cur
                    .edits
                    .add_row(result.rows.len(), result.columns.len());
                // The new row is selected, so the Details panel is ready to take its values.
                self.tabs.cur.view.select_only(row);
            }
            ui.separator();
            let busy = matches!(self.status, Status::Busy(_));
            let can_commit = pending > 0 && !busy;
            if ui
                .add_enabled(can_commit, egui::Button::new(format!("Commit ({pending})")))
                .on_hover_text("Ctrl+S")
                .clicked()
                || (commit_key && can_commit)
            {
                self.commit(&page);
            }
            if pending > 0 {
                ui.colored_label(
                    STAGED,
                    format!("{pending} unsaved, nothing has been sent yet"),
                );
            }
            if ui
                .add_enabled(pending > 0, egui::Button::new("Preview SQL"))
                .on_hover_text("Shown in the Changes panel")
                .clicked()
            {
                self.side = Some(Side::Changes);
            }
            if ui
                .add_enabled(pending > 0, egui::Button::new("Discard"))
                .clicked()
            {
                self.tabs.cur.edits.clear();
            }
        });
    }

    /// Starts saving the staged edits, after the connection's safe mode has had its say.
    fn commit(&mut self, page: &PageInfo) {
        let tab = self.tabs.cur.id;
        match self.safe_mode() {
            SafeMode::ReadOnly => {
                self.status = Status::Error("this connection is read-only".into());
            }
            SafeMode::Confirm => {
                self.confirm = Some(Confirm::Commit {
                    tab,
                    page: page.clone(),
                });
            }
            SafeMode::Silent => self.do_commit(tab, page),
        }
    }

    fn do_commit(&mut self, tab: u64, page: &PageInfo) {
        let Some(t) = self.tabs.find(tab) else { return };
        let Some(result) = &t.result else { return };
        match t.edits.changes(result, &page.info) {
            Ok(changes) => {
                self.status = Status::Busy("saving");
                self.worker.send(Cmd::Apply {
                    tab,
                    schema: page.schema.clone(),
                    table: page.table.clone(),
                    info: page.info.clone(),
                    changes,
                });
            }
            Err(e) => self.status = Status::Error(e),
        }
    }

    fn grid(&mut self, ui: &mut egui::Ui) {
        let Some(result) = &self.tabs.cur.result else {
            ui.label("Run a query or double-click a table.");
            return;
        };
        if result.columns.is_empty() {
            ui.label(match result.rows_affected {
                Some(1) => "OK, 1 row affected".to_string(),
                Some(n) => format!("OK, {n} rows affected"),
                None => "OK".into(),
            });
            return;
        }
        let none = TableInfo::default();
        let info = self.tabs.cur.page.as_ref().map_or(&none, |p| &*p.info);
        let mode = self.grid_mode(info);
        let sort: &[SortKey] = self.tabs.cur.page.as_ref().map_or(&[], |p| &p.sort);
        let event = grid::show(
            ui,
            result,
            info,
            &mut self.tabs.cur.edits,
            &mut self.tabs.cur.view,
            mode,
            sort,
        );
        match event {
            Some(grid::GridEvent::Sort(column)) => self.toggle_sort(&column),
            Some(grid::GridEvent::Filter(condition)) => self.add_filter(&condition),
            Some(grid::GridEvent::NearEnd) => self.load_next(false),
            None => {}
        }
    }

    /// Reads the next batch of what the tab shows and adds it to the result: the grid asks when the user
    /// scrolls within a screen or two of the last row, and the pager's Load more button asks on demand
    /// (`explain`). The batch is the rows-per-load setting, cut to what still fits under `MAX_RESULT_CELLS`;
    /// when nothing fits, the pager's Next moves the window instead.
    fn load_next(&mut self, explain: bool) {
        let tab = &self.tabs.cur;
        if matches!(self.status, Status::Busy(_)) || tab.error.is_some() || self.lost.is_some() {
            return;
        }
        let Some(result) = &tab.result else {
            return;
        };
        let id = tab.id;
        let Some(page) = tab.page.clone() else {
            // A query result: continue its cursor.
            if tab.more {
                self.status = Status::Busy("loading more");
                self.worker.send(Cmd::More {
                    tab: id,
                    rows: self.rows_per_load,
                });
            }
            return;
        };
        let rows = result.rows.len();
        if page.at_end || rows == 0 {
            return;
        }
        let batch = append_rows(self.rows_per_load, result.columns.len(), rows);
        if batch == 0 {
            if explain {
                self.status = Status::Info(format!(
                    "{} rows are loaded, the most one result holds: use Next to move on",
                    group(rows as u64)
                ));
            }
            return;
        }
        let keyed = !page.info.primary_key.is_empty() && page.sort.is_empty();
        let position = if keyed {
            match self.key_of(&page, true) {
                Some(key) => Position::After(key),
                None => return,
            }
        } else {
            Position::Offset(page.offset.unwrap_or(0) + rows as u64)
        };
        self.status = Status::Busy("loading more");
        self.worker
            .send(page_cmd_with(id, &page, position, 0, true, Some(batch)));
    }

    /// The rows-per-load choice. Returns true when it changed (and was saved).
    fn rows_selector(&mut self, ui: &mut egui::Ui) -> bool {
        const CHOICES: [u64; 7] = [100, 200, 500, 1_000, 2_000, 5_000, 10_000];
        let before = self.rows_per_load;
        let label = match self.rows_per_load {
            None => "Rows: auto".to_string(),
            Some(n) => format!("Rows: {}", group(n)),
        };
        egui::ComboBox::from_id_salt("rows_per_load")
            .selected_text(label)
            .width(110.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.rows_per_load, None, "Auto (by width)");
                for n in CHOICES {
                    ui.selectable_value(&mut self.rows_per_load, Some(n), group(n));
                }
            })
            .response
            .on_hover_text(
                "Rows read by one load: a page, or one batch while scrolling. A wide table gets fewer, so one result stays within the memory limit.",
            );
        if self.rows_per_load != before {
            crate::config::save_rows_per_load(self.rows_per_load);
            return true;
        }
        false
    }

    /// Header click: ascending, then descending, then back to the primary key order.
    fn toggle_sort(&mut self, column: &str) {
        let Some(page) = self.tabs.cur.page.clone() else {
            return;
        };
        if self.blocked_by_pending() {
            return;
        }
        let next = match page.sort.iter().find(|k| k.column == column) {
            None => vec![SortKey {
                column: column.to_string(),
                descending: false,
            }],
            Some(k) if !k.descending => vec![SortKey {
                column: column.to_string(),
                descending: true,
            }],
            Some(_) => Vec::new(),
        };
        let page = PageInfo { sort: next, ..page };
        self.go(&page, Position::First, 0);
    }

    /// Reloads the table from its start with this filter (`None` clears it).
    fn set_filter(&mut self, filter: Option<String>) {
        let Some(page) = self.tabs.cur.page.clone() else {
            return;
        };
        if self.blocked_by_pending() {
            return;
        }
        if let Some(text) = &filter
            && let Err(e) = validate_filter(text)
        {
            self.status = Status::Error(e.to_string());
            return;
        }
        self.tabs.cur.filter_text = filter.clone().unwrap_or_default();
        let page = PageInfo { filter, ..page };
        self.go(&page, Position::First, 0);
    }

    /// Narrows the current filter with one more condition (from a cell's context menu).
    fn add_filter(&mut self, condition: &str) {
        let combined = match self.tabs.cur.page.as_ref().and_then(|p| p.filter.clone()) {
            Some(existing) => format!("({existing}) AND ({condition})"),
            None => condition.to_string(),
        };
        self.set_filter(Some(combined));
    }

    /// The filter box: a condition typed as SQL, e.g. `age > 30 AND city = 'Jakarta'`.
    fn filter_bar(&mut self, ui: &mut egui::Ui) {
        if self.tabs.cur.page.is_none() {
            return;
        }
        let active = self
            .tabs
            .cur
            .page
            .as_ref()
            .is_some_and(|p| p.filter.is_some());
        let mut apply = false;
        let mut clear = false;
        ui.horizontal(|ui| {
            ui.label("Filter");
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.tabs.cur.filter_text)
                    .hint_text("age > 30 AND city = 'Jakarta'")
                    .desired_width(360.0),
            );
            if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                apply = true;
            }
            if ui.button("Apply").clicked() {
                apply = true;
            }
            if ui
                .add_enabled(
                    active || !self.tabs.cur.filter_text.is_empty(),
                    egui::Button::new("Clear"),
                )
                .clicked()
            {
                clear = true;
            }
            if active {
                ui.colored_label(ui.visuals().selection.bg_fill, "filtered");
            }
        });
        if clear {
            self.set_filter(None);
        } else if apply {
            let text = self.tabs.cur.filter_text.trim().to_string();
            self.set_filter((!text.is_empty()).then_some(text));
        }
    }

    /// Under a query result: how many rows are loaded and a button for the next batch.
    fn result_bar(&mut self, ui: &mut egui::Ui) {
        // A statement that returns no rows (an UPDATE) has nothing to count; the grid says what it did.
        if self.tabs.cur.page.is_some()
            || self
                .tabs
                .cur
                .result
                .as_ref()
                .is_none_or(|r| r.columns.is_empty())
        {
            return;
        }
        let rows = self.tabs.cur.result.as_ref().map_or(0, |r| r.rows.len());
        let busy = matches!(self.status, Status::Busy(_));
        ui.horizontal(|ui| {
            ui.label(format!("{} rows loaded", group(rows as u64)));
            if self.tabs.cur.more {
                if ui
                    .add_enabled(!busy, egui::Button::new("Load more"))
                    .clicked()
                {
                    self.status = Status::Busy("loading more");
                    self.worker.send(Cmd::More {
                        tab: self.tabs.cur.id,
                        rows: self.rows_per_load,
                    });
                }
            } else if self.tabs.cur.result.as_ref().is_some_and(|r| r.truncated) {
                ui.weak("capped at the first rows");
            }
            ui.separator();
            self.rows_selector(ui);
        });
    }
}

impl eframe::App for DibiApp {
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // Nothing to hide on the launcher until a connection is saved.
        let can_toggle = self.connected || self.launcher.has_connections();
        if can_toggle && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::B)) {
            self.sidebar_open = !self.sidebar_open;
        }
        if !self.connected {
            // Inset from the edges: the window's bottom corners are rounded and would clip the text.
            self.status_bar(ui, 18);
            self.launcher_screen(ui);
            return;
        }
        // The sidebar runs the full height (the traffic lights sit on it), and the title bar with
        // the tabs, the panels on the right and the status line belong to the work area beside it.
        if self.sidebar_open {
            self.workspace_sidebar(ui);
        }
        self.status_bar(ui, if self.sidebar_open { 12 } else { 18 });
        self.top_bar(ui);
        self.connection_bar(ui);
        self.lost_bar(ui);

        self.confirm_window(ui.ctx());
        self.column_window(ui.ctx());

        if let Some(side) = self.side {
            egui::Panel::right("side")
                .default_size(300.0)
                .min_size(220.0)
                .show(ui, |ui| match side {
                    Side::Schema => self.schema_panel(ui),
                    Side::Details => self.details_panel(ui),
                    Side::Changes => self.changes_panel(ui),
                });
        }

        egui::CentralPanel::default().show(ui, |ui| {
            if self.console.open {
                egui::Panel::bottom("console")
                    .resizable(true)
                    .default_size(200.0)
                    .min_size(80.0)
                    .show(ui, |ui| self.console_panel(ui));
            }
            match self.tabs.cur.kind {
                Kind::Query => self.query_panel(ui),
                Kind::Table { .. } | Kind::List { .. } => {}
            }
            self.error_bar(ui);
            self.pager(ui);
            self.filter_bar(ui);
            self.edit_bar(ui);
            self.result_bar(ui);
            self.grid(ui);
        });
    }
}

fn too_many_tabs() -> Status {
    Status::Error(format!("{MAX_TABS} tabs are open: close one first"))
}

/// The SQL of the edits staged in `tab`, one statement each.
fn preview_of(tab: &Tab, page: &PageInfo) -> Result<Vec<String>, String> {
    let result = tab.result.as_ref().ok_or("nothing loaded")?;
    let changes = tab.edits.changes(result, &page.info)?;
    changes
        .iter()
        .map(|c| {
            c.to_sql(&page.schema, &page.table, &page.info)
                .map_err(|e| e.to_string())
        })
        .collect()
}

/// The primary key values of the first or last row of the page `tab` shows.
fn key_in(tab: &Tab, page: &PageInfo, last: bool) -> Option<Vec<Cell>> {
    let result = tab.result.as_ref()?;
    let row = if last {
        result.rows.last()?
    } else {
        result.rows.first()?
    };
    page.info
        .primary_key
        .iter()
        .map(|k| {
            result
                .columns
                .iter()
                .position(|c| c == k)
                .map(|i| row[i].clone())
        })
        .collect()
}

/// The command that reads `position` of the table `page` describes, for the tab that shows it.
fn page_cmd(tab: u64, page: &PageInfo, position: Position, base: u64, limit: Option<u64>) -> Cmd {
    page_cmd_with(tab, page, position, base, false, limit)
}

fn page_cmd_with(
    tab: u64,
    page: &PageInfo,
    position: Position,
    base: u64,
    append: bool,
    limit: Option<u64>,
) -> Cmd {
    Cmd::Page {
        tab,
        schema: page.schema.clone(),
        table: page.table.clone(),
        position,
        columns: page.columns.clone(),
        filter: page.filter.clone(),
        writable: page.writable,
        sort: page.sort.clone(),
        base,
        append,
        limit,
    }
}

/// What the worker needs to connect: the profile, and the SSH tunnel to open first, if any.
fn profile_of(saved: &Saved, password: Option<String>) -> (Profile, Option<crate::config::Ssh>) {
    let profile = Profile {
        name: saved.name.clone(),
        dialect: saved.dialect,
        host: saved.host.clone(),
        port: saved.port,
        user: saved.user.clone(),
        password,
        database: saved.database.clone(),
        ssl: saved.ssl,
        ca_file: (!saved.ca_file.is_empty()).then(|| saved.ca_file.clone()),
        connect_timeout_secs: saved.timeout_secs,
        read_only: saved.safe_mode == SafeMode::ReadOnly,
        bootstrap: saved.bootstrap.clone(),
    };
    (profile, saved.ssh.clone())
}

/// `1234567` -> `1,234,567`.
fn group(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::group;

    #[test]
    fn groups_thousands() {
        assert_eq!(group(0), "0");
        assert_eq!(group(999), "999");
        assert_eq!(group(1000), "1,000");
        assert_eq!(group(2_136_061), "2,136,061");
    }
}
