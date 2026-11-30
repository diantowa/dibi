//! Managing connections before one is open: the list (grouped), the database picker, the connection form
//! with every setting, import and export, and group names. It owns the saved connections and the config
//! file; the app only hears about it when the user wants to connect or test.

use std::collections::HashMap;

use dibi_db::{Dialect, SslMode};
use eframe::egui::{self, Color32, Sense};

use crate::config::{self, SafeMode, Saved, Ssh, StatusColor, Store};
use crate::vault::{PasswordStore, Vault, apply_remember};
use crate::welcome::{self, ListAction, ListState, PickAction, PickState};

/// What the launcher asks the app to do. The password is what the user typed (or imported), if anything.
pub enum Request {
    Connect(Saved, Option<String>),
    Test(Saved, Option<String>),
}

#[derive(Clone, PartialEq, Eq)]
enum Screen {
    List,
    Pick,
    /// The connection form. `Some(name)` edits the saved connection with that name; `None` makes a new one.
    Edit(Option<String>),
    Import,
}

/// New group or rename.
enum GroupPrompt {
    New(String),
    /// A new group that the connection with this index moves into as soon as it exists.
    NewFor {
        index: usize,
        text: String,
    },
    Rename {
        old: String,
        text: String,
    },
}

/// The fields of the connection form. Numbers and lists are kept as text while being typed.
struct Form {
    saved: Saved,
    password: String,
    /// Keep the password in the vault (see `vault.rs`) so it need not be typed again.
    remember: bool,
    port: String,
    ssh_enabled: bool,
    ssh_port: String,
    timeout: String,
    bootstrap: String,
    /// A group typed in rather than picked; wins over the picked one.
    new_group: String,
}

impl Form {
    fn new(saved: Saved) -> Self {
        let ssh = saved.ssh.clone();
        Self {
            port: saved.port.to_string(),
            ssh_enabled: ssh.is_some(),
            ssh_port: ssh.as_ref().map_or(22, |s| s.port).to_string(),
            timeout: saved.timeout_secs.to_string(),
            bootstrap: saved.bootstrap.join("\n"),
            new_group: String::new(),
            password: String::new(),
            remember: false,
            saved,
        }
    }

    /// The form as a connection, or the first thing wrong with it.
    fn build(&self) -> Result<Saved, String> {
        let mut s = self.saved.clone();
        s.host = s.host.trim().to_string();
        if s.host.is_empty() {
            return Err("the host is empty".into());
        }
        s.port = self
            .port
            .trim()
            .parse()
            .map_err(|_| "the port must be a number".to_string())?;
        s.timeout_secs = self
            .timeout
            .trim()
            .parse::<u64>()
            .map_err(|_| "the timeout must be a number of seconds".to_string())?
            .clamp(1, 600);
        s.user = s.user.trim().to_string();
        s.database = s.database.trim().to_string();
        s.tag = s.tag.trim().to_string();
        s.name = s.name.trim().to_string();
        let typed = self.new_group.trim();
        if !typed.is_empty() {
            s.group = typed.to_string();
        }
        s.ca_file = s.ca_file.trim().to_string();
        s.bootstrap = self
            .bootstrap
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        s.ssh = if self.ssh_enabled {
            let ssh = self.saved.ssh.clone().unwrap_or(Ssh {
                host: String::new(),
                port: 22,
                user: String::new(),
                key_file: String::new(),
            });
            if ssh.host.trim().is_empty() {
                return Err("the SSH host is empty".into());
            }
            Some(Ssh {
                port: self
                    .ssh_port
                    .trim()
                    .parse()
                    .map_err(|_| "the SSH port must be a number".to_string())?,
                host: ssh.host.trim().to_string(),
                user: ssh.user.trim().to_string(),
                key_file: ssh.key_file.trim().to_string(),
            })
        } else {
            None
        };
        if s.ssl == SslMode::VerifyFull && s.ssh.is_some() {
            return Err(
                "VERIFY FULL checks the host name, which is 127.0.0.1 through an SSH tunnel; use REQUIRE with SSH".into(),
            );
        }
        Ok(s)
    }
}

#[derive(Default)]
struct ImportState {
    text: String,
    path: String,
    export_path: String,
}

pub struct Launcher {
    pub store: Store,
    screen: Screen,
    list: ListState,
    pick: PickState,
    form: Form,
    import: ImportState,
    group_prompt: Option<GroupPrompt>,
    /// A line under the search box: (is an error, text).
    pub notice: Option<(bool, String)>,
    /// Result of the last Test button, shown in the form.
    pub test_result: Option<Result<String, String>>,
    pub testing: bool,
    /// Passwords found in imported URLs, by connection name. Used once, never written to disk.
    session_passwords: HashMap<String, String>,
    /// Saved passwords; `None` (tests, no config folder) means passwords are not kept.
    passwords: Option<Box<dyn PasswordStore>>,
    /// Where changes are saved; `None` keeps them in memory (tests).
    file: Option<std::path::PathBuf>,
}

impl Default for Launcher {
    fn default() -> Self {
        let mut launcher = Self::with_store(config::load());
        launcher.file = config::path();
        launcher.passwords = launcher
            .file
            .as_deref()
            .map(|f| Box::new(Vault::beside(f)) as Box<dyn PasswordStore>);
        launcher
    }
}

impl Launcher {
    pub fn with_store(store: Store) -> Self {
        Self {
            store,
            screen: Screen::List,
            list: ListState::default(),
            pick: PickState::default(),
            form: Form::new(Saved::new(Dialect::Postgres)),
            import: ImportState::default(),
            group_prompt: None,
            notice: None,
            test_result: None,
            testing: false,
            session_passwords: HashMap::new(),
            passwords: None,
            file: None,
        }
    }

    /// The password to connect with: one that came with an imported URL (handed out once), else the saved one.
    pub fn take_password(&mut self, name: &str) -> Option<String> {
        self.session_passwords
            .remove(name)
            .or_else(|| self.passwords.as_ref()?.get(name))
    }

    /// What was typed, or else what is saved for this connection.
    fn password_for(&self, name: &str, typed: &str) -> Option<String> {
        if typed.is_empty() {
            self.passwords.as_ref()?.get(name)
        } else {
            Some(typed.to_string())
        }
    }

    /// Keeps the password of a connection (the prompt that opens when a server asks for one).
    pub fn remember_password(&mut self, name: &str, password: &str) {
        if let Some(store) = &self.passwords
            && let Err(e) = store.set(name, password)
        {
            self.notice = Some((true, format!("could not save the password: {e}")));
        }
    }

    /// Whether there is a vault to save passwords in.
    pub fn can_save_passwords(&self) -> bool {
        self.passwords.is_some()
    }

    /// Whether a password is saved for this connection.
    pub fn has_saved_password(&self, name: &str) -> bool {
        self.passwords.as_ref().is_some_and(|p| p.contains(name))
    }

    fn forget_password(&mut self, name: &str) {
        if let Some(store) = &self.passwords
            && let Err(e) = store.remove(name)
        {
            self.notice = Some((true, format!("could not remove the saved password: {e}")));
        }
    }

    /// Back to the list (used after a successful connect).
    pub fn show_list(&mut self) {
        self.screen = Screen::List;
    }

    fn persist(&mut self) {
        let Some(path) = &self.file else { return };
        if let Err(e) = config::write_file(path, &config::render(&self.store)) {
            self.notice = Some((true, format!("could not save connections: {e}")));
        }
    }

    /// Whether there is anything for the sidebar to list. With nothing saved the launcher shows only
    /// the start panel.
    pub fn has_connections(&self) -> bool {
        !self.store.connections.is_empty() || !self.store.all_groups().is_empty()
    }

    /// The sidebar: the saved connections, always on screen (next to the list, the picker and the form).
    pub fn sidebar(&mut self, ui: &mut egui::Ui, busy: bool, open: &mut bool) -> Option<Request> {
        let keyboard = matches!(self.screen, Screen::List);
        let action = welcome::sidebar(ui, &self.store, &mut self.list, busy, keyboard, open, None)?;
        self.run_list(action)
    }

    /// The same list beside an open connection (`active` is its name): a double-click asks to switch to
    /// another one. The keyboard is left to the workspace, so arrows and Enter never switch by accident.
    pub fn workspace_sidebar(
        &mut self,
        ui: &mut egui::Ui,
        busy: bool,
        open: &mut bool,
        active: &str,
    ) -> Option<Request> {
        let action = welcome::sidebar(
            ui,
            &self.store,
            &mut self.list,
            busy,
            false,
            open,
            Some(active),
        )?;
        self.run_list(action)
    }

    pub fn show(&mut self, ui: &mut egui::Ui, busy: bool) -> Option<Request> {
        let mut request = None;
        egui::Frame::NONE
            .inner_margin(egui::Margin {
                left: 24,
                right: 24,
                top: crate::titlebar::HEIGHT as i8,
                bottom: 0,
            })
            .show(ui, |ui| match self.screen.clone() {
                Screen::List => {
                    let notice = self.notice.as_ref().map(|(e, t)| (*e, t.as_str()));
                    let action = welcome::start(ui, busy, notice);
                    if let Some(action) = action {
                        request = self.run_list(action);
                    }
                }
                Screen::Pick => {
                    if let Some(action) = welcome::picker(ui, &mut self.pick) {
                        self.run_pick(action);
                    }
                }
                Screen::Edit(original) => request = self.edit_screen(ui, original, busy),
                Screen::Import => self.import_screen(ui),
            });
        self.group_window(ui.ctx());
        request
    }

    fn run_list(&mut self, action: ListAction) -> Option<Request> {
        self.notice = None;
        match action {
            ListAction::Connect(i) => {
                let saved = self.store.connections.get(i)?.clone();
                let password = self.take_password(&saved.name);
                return Some(Request::Connect(saved, password));
            }
            ListAction::Edit(i) => {
                let saved = self.store.connections.get(i)?.clone();
                self.form = Form::new(saved.clone());
                self.form.remember = self.has_saved_password(&saved.name);
                self.test_result = None;
                self.screen = Screen::Edit(Some(saved.name));
            }
            ListAction::Duplicate(i) => {
                let mut copy = self.store.connections.get(i)?.clone();
                let original = copy.name.clone();
                copy.name = format!("{original} copy");
                let name = self.store.add_unique(copy);
                if let Some(password) = self.passwords.as_ref().and_then(|p| p.get(&original)) {
                    self.remember_password(&name, &password);
                }
                // Put the copy right after the original.
                if let Some(pos) = self.store.connections.iter().position(|c| c.name == name) {
                    let item = self.store.connections.remove(pos);
                    self.store
                        .connections
                        .insert((i + 1).min(self.store.connections.len()), item);
                }
                self.persist();
            }
            ListAction::Delete(i) => {
                if i < self.store.connections.len() {
                    let removed = self.store.connections.remove(i);
                    self.forget_password(&removed.name);
                    self.persist();
                }
            }
            ListAction::Move(i, group) => {
                if let Some(c) = self.store.connections.get_mut(i) {
                    c.group = group;
                    self.persist();
                }
            }
            ListAction::NewGroup(index) => {
                self.group_prompt = Some(match index {
                    Some(index) => GroupPrompt::NewFor {
                        index,
                        text: String::new(),
                    },
                    None => GroupPrompt::New(String::new()),
                })
            }
            ListAction::RenameGroup(old) => {
                self.group_prompt = Some(GroupPrompt::Rename {
                    text: old.clone(),
                    old,
                })
            }
            ListAction::DeleteGroup(name) => {
                self.store.groups.retain(|g| g != &name);
                for c in self
                    .store
                    .connections
                    .iter_mut()
                    .filter(|c| c.group == name)
                {
                    c.group.clear();
                }
                self.persist();
            }
            ListAction::New => {
                self.pick = PickState::default();
                self.screen = Screen::Pick;
            }
            ListAction::Import => self.screen = Screen::Import,
        }
        None
    }

    fn run_pick(&mut self, action: PickAction) {
        match action {
            PickAction::Cancel => self.screen = Screen::List,
            PickAction::Import => self.screen = Screen::Import,
            PickAction::NewGroup => self.group_prompt = Some(GroupPrompt::New(String::new())),
            PickAction::Create(dialect) => {
                self.form = Form::new(Saved::new(dialect));
                self.test_result = None;
                self.screen = Screen::Edit(None);
            }
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // The connection form
    // -----------------------------------------------------------------------------------------------------------

    fn edit_screen(
        &mut self,
        ui: &mut egui::Ui,
        original: Option<String>,
        busy: bool,
    ) -> Option<Request> {
        let mut request = None;
        let groups = self.store.all_groups();
        ui.add_space(14.0);
        ui.heading(format!(
            "{} Connection",
            welcome::driver_name(self.form.saved.dialect)
        ));
        ui.add_space(6.0);
        let mut test = false;
        let mut save = false;
        let mut connect = false;
        let mut cancel = false;
        let mut delete = false;
        let vault_on = self.passwords.is_some();
        let has_saved = original
            .as_deref()
            .is_some_and(|n| self.has_saved_password(n));

        egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(ui.available_height() - 52.0).show(ui, |ui| {
            let form = &mut self.form;
            section(ui, "General", |ui| {
                let name_hint = form.saved.default_name();
                row(ui, "Name", |ui| {
                    ui.add(egui::TextEdit::singleline(&mut form.saved.name).hint_text(name_hint.clone()).desired_width(280.0));
                });
                row(ui, "Status color", |ui| {
                    for color in StatusColor::ALL {
                        color_chip(ui, color, &mut form.saved.color);
                    }
                });
                row(ui, "Tag", |ui| {
                    ui.add(egui::TextEdit::singleline(&mut form.saved.tag).hint_text("e.g. prod, staging").desired_width(280.0));
                });
                row(ui, "Group", |ui| {
                    let shown = if form.saved.group.is_empty() { "No group".to_string() } else { form.saved.group.clone() };
                    egui::ComboBox::from_id_salt("group").selected_text(shown).width(180.0).show_ui(ui, |ui| {
                        ui.selectable_value(&mut form.saved.group, String::new(), "No group");
                        for g in &groups {
                            ui.selectable_value(&mut form.saved.group, g.clone(), g);
                        }
                    });
                    ui.add(egui::TextEdit::singleline(&mut form.new_group).hint_text("or a new group").desired_width(140.0));
                });
                row(ui, "Safe mode", |ui| {
                    egui::ComboBox::from_id_salt("safe")
                        .selected_text(form.saved.safe_mode.label())
                        .width(280.0)
                        .show_ui(ui, |ui| {
                            for mode in SafeMode::ALL {
                                ui.selectable_value(&mut form.saved.safe_mode, mode, mode.label());
                            }
                        });
                });
            });

            section(ui, "Connection", |ui| {
                row(ui, "Host/Socket", |ui| {
                    ui.add(egui::TextEdit::singleline(&mut form.saved.host).desired_width(280.0));
                    ui.label("Port");
                    ui.add(egui::TextEdit::singleline(&mut form.port).desired_width(60.0));
                });
                row(ui, "User", |ui| {
                    ui.add(egui::TextEdit::singleline(&mut form.saved.user).hint_text("user name").desired_width(280.0));
                });
                row(ui, "Password", |ui| {
                    let hint = match (form.remember, has_saved) {
                        (true, true) => "saved; leave empty to keep it",
                        (true, false) => "will be saved",
                        _ => "kept only while the app is open",
                    };
                    ui.add(
                        egui::TextEdit::singleline(&mut form.password)
                            .password(true)
                            .hint_text(hint)
                            .desired_width(280.0),
                    );
                    if vault_on {
                        ui.checkbox(&mut form.remember, "Save password")
                            .on_hover_text("Stored encrypted on this computer (vault.bin), not in connections.conf");
                    }
                });
                row(ui, "Database", |ui| {
                    let hint = dibi_db::for_dialect(form.saved.dialect).map_or("", |d| d.database_hint());
                    ui.add(egui::TextEdit::singleline(&mut form.saved.database).hint_text(hint).desired_width(280.0));
                });
                row(ui, "SSL mode", |ui| {
                    egui::ComboBox::from_id_salt("ssl").selected_text(form.saved.ssl.label()).width(160.0).show_ui(ui, |ui| {
                        for mode in SslMode::ALL {
                            ui.selectable_value(&mut form.saved.ssl, mode, mode.label());
                        }
                    });
                    ui.weak(match form.saved.ssl {
                        SslMode::Disable => "never encrypted",
                        SslMode::Prefer => "encrypted if the server offers it",
                        SslMode::Require => "encrypted, certificate not checked",
                        SslMode::VerifyFull => "encrypted, certificate and host name checked",
                    });
                });
                if form.saved.ssl == SslMode::VerifyFull {
                    row(ui, "CA certificate", |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut form.saved.ca_file)
                                .hint_text("PEM file; empty uses the built-in public roots")
                                .desired_width(420.0),
                        );
                    });
                }
            });

            section(ui, "Over SSH", |ui| {
                row(ui, "Tunnel", |ui| {
                    ui.checkbox(&mut form.ssh_enabled, "Reach the server through an SSH jump host");
                });
                if form.ssh_enabled {
                    let ssh = form.saved.ssh.get_or_insert(Ssh {
                        host: String::new(),
                        port: 22,
                        user: String::new(),
                        key_file: String::new(),
                    });
                    row(ui, "SSH host", |ui| {
                        ui.add(egui::TextEdit::singleline(&mut ssh.host).hint_text("bastion.example.com").desired_width(280.0));
                        ui.label("Port");
                        ui.add(egui::TextEdit::singleline(&mut form.ssh_port).desired_width(60.0));
                    });
                    row(ui, "SSH user", |ui| {
                        ui.add(egui::TextEdit::singleline(&mut ssh.user).desired_width(280.0));
                    });
                    row(ui, "Key file", |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut ssh.key_file)
                                .hint_text("private key; empty uses your ssh agent and default keys")
                                .desired_width(420.0),
                        );
                    });
                    ui.weak("Uses the system `ssh`. Authentication is by key or agent; it cannot ask for a password.");
                }
            });

            section(ui, "Other options", |ui| {
                row(ui, "Timeout (s)", |ui| {
                    ui.add(egui::TextEdit::singleline(&mut form.timeout).desired_width(60.0));
                });
                row(ui, "Bootstrap SQL", |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut form.bootstrap)
                            .hint_text("One statement per line, run after connecting.\nSET search_path TO app")
                            .font(egui::TextStyle::Monospace)
                            .desired_rows(3)
                            .desired_width(420.0),
                    );
                });
            });

            if let Some(result) = &self.test_result {
                ui.add_space(4.0);
                match result {
                    Ok(text) => ui.colored_label(Color32::LIGHT_GREEN, text),
                    Err(text) => ui.colored_label(Color32::LIGHT_RED, text),
                };
            }
            if let Some((true, text)) = &self.notice {
                ui.colored_label(Color32::LIGHT_RED, text);
            }
        });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !busy,
                    egui::Button::new("Save & Connect").fill(ui.visuals().selection.bg_fill),
                )
                .clicked()
            {
                connect = true;
            }
            if ui.button("Save").clicked() {
                save = true;
            }
            if ui
                .add_enabled(!busy && !self.testing, egui::Button::new("Test"))
                .clicked()
            {
                test = true;
            }
            if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                cancel = true;
            }
            if original.is_some() && ui.button("Delete").clicked() {
                delete = true;
            }
            if self.testing {
                ui.spinner();
                ui.label("Testing");
            }
        });

        if test {
            match self.form.build() {
                Ok(saved) => {
                    self.notice = None;
                    self.test_result = None;
                    self.testing = true;
                    let password =
                        self.password_for(original.as_deref().unwrap_or(""), &self.form.password);
                    request = Some(Request::Test(saved, password));
                }
                Err(e) => self.notice = Some((true, e)),
            }
        } else if save || connect {
            match self.form.build() {
                Ok(saved) => {
                    self.notice = None;
                    let typed =
                        (!self.form.password.is_empty()).then(|| self.form.password.clone());
                    let name = self.save_connection(saved, original.as_deref());
                    if let Some(store) = &self.passwords
                        && let Err(e) = apply_remember(
                            store.as_ref(),
                            original.as_deref(),
                            &name,
                            typed.as_deref(),
                            self.form.remember,
                        )
                    {
                        self.notice = Some((true, format!("could not save the password: {e}")));
                    }
                    let password = self.password_for(&name, typed.as_deref().unwrap_or(""));
                    self.screen = Screen::List;
                    if connect
                        && let Some(saved) = self
                            .store
                            .connections
                            .iter()
                            .find(|c| c.name == name)
                            .cloned()
                    {
                        request = Some(Request::Connect(saved, password));
                    }
                }
                Err(e) => self.notice = Some((true, e)),
            }
        } else if delete {
            if let Some(name) = original {
                self.store.connections.retain(|c| c.name != name);
                self.forget_password(&name);
                self.persist();
            }
            self.screen = Screen::List;
        } else if cancel {
            self.notice = None;
            self.screen = Screen::List;
        }
        request
    }

    /// Stores a connection from the form: replaces the one being edited (keeping its place, even if it was
    /// renamed), or adds a new one under a name that is not taken. Returns the name it ended up with.
    fn save_connection(&mut self, mut saved: Saved, original: Option<&str>) -> String {
        if saved.name.is_empty() {
            saved.name = saved.default_name();
        }
        let position =
            original.and_then(|o| self.store.connections.iter().position(|c| c.name == o));
        let name = match position {
            Some(pos) => {
                // Renaming onto another existing connection would make two with one name.
                let clash = self
                    .store
                    .connections
                    .iter()
                    .enumerate()
                    .any(|(i, c)| i != pos && c.name == saved.name);
                if clash {
                    let base = saved.name.clone();
                    let mut n = 2;
                    while self.store.connections.iter().any(|c| c.name == saved.name) {
                        saved.name = format!("{base} {n}");
                        n += 1;
                    }
                }
                let name = saved.name.clone();
                self.store.connections[pos] = saved;
                name
            }
            None => self.store.add_unique(saved),
        };
        self.persist();
        name
    }

    // -----------------------------------------------------------------------------------------------------------
    // Import and export
    // -----------------------------------------------------------------------------------------------------------

    fn import_screen(&mut self, ui: &mut egui::Ui) {
        ui.add_space(14.0);
        ui.heading("Import connections");
        ui.add_space(6.0);
        ui.label("Paste connection URLs (one per line), or give a file: a list of URLs or a DiBi connections file.");
        ui.weak("postgresql://user:pass@host:5432/db?sslmode=require   cratedb://crate@host:5432/doc   jdbc:postgresql://host/db?user=u");
        ui.add_space(8.0);
        ui.add(
            egui::TextEdit::multiline(&mut self.import.text)
                .hint_text("postgresql://…")
                .font(egui::TextStyle::Monospace)
                .desired_rows(7)
                .desired_width(ui.available_width().min(640.0)),
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label("File");
            ui.add(
                egui::TextEdit::singleline(&mut self.import.path)
                    .hint_text("/path/to/connections.conf")
                    .desired_width(420.0),
            );
        });
        ui.add_space(8.0);
        let mut do_import = false;
        let mut back = false;
        ui.horizontal(|ui| {
            if ui
                .add(egui::Button::new("Import").fill(ui.visuals().selection.bg_fill))
                .clicked()
            {
                do_import = true;
            }
            if ui.button("Back").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                back = true;
            }
        });
        ui.add_space(12.0);
        ui.separator();
        ui.label(egui::RichText::new("Export").strong());
        ui.weak("Writes every connection and group to a file you can import elsewhere. Passwords are never included.");
        let mut do_export = false;
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.import.export_path)
                    .hint_text("/path/to/dibi-connections.conf")
                    .desired_width(420.0),
            );
            if ui.button("Export").clicked() {
                do_export = true;
            }
        });
        if let Some((is_error, text)) = &self.notice {
            ui.add_space(6.0);
            ui.colored_label(
                if *is_error {
                    Color32::LIGHT_RED
                } else {
                    ui.visuals().text_color()
                },
                text,
            );
        }
        if do_import {
            self.run_import();
        } else if do_export {
            self.run_export();
        } else if back {
            self.notice = None;
            self.screen = Screen::List;
        }
    }

    fn run_import(&mut self) {
        let mut text = self.import.text.clone();
        let path = self.import.path.trim();
        if !path.is_empty() {
            match std::fs::read_to_string(path) {
                Ok(file) => {
                    text.push('\n');
                    text.push_str(&file);
                }
                Err(e) => return self.notice = Some((true, format!("cannot read {path}: {e}"))),
            }
        }
        if text.trim().is_empty() {
            return self.notice =
                Some((true, "nothing to import: paste URLs or give a file".into()));
        }
        let imported = config::import(&text);
        let count = imported.connections.len();
        let mut with_password = Vec::new();
        for saved in imported.connections {
            let original = saved.name.clone();
            let name = self.store.add_unique(saved);
            if let Some((_, p)) = imported.passwords.iter().find(|(n, _)| *n == original) {
                with_password.push((name, p.clone()));
            }
        }
        for g in imported.groups {
            if !self.store.groups.contains(&g) {
                self.store.groups.push(g);
            }
        }
        self.session_passwords.extend(with_password);
        self.persist();
        let mut message = format!(
            "Imported {count} connection{}.",
            if count == 1 { "" } else { "s" }
        );
        if !imported.skipped.is_empty() {
            message.push_str(&format!(
                " Skipped {}: {}",
                imported.skipped.len(),
                imported.skipped.join("; ")
            ));
        }
        if !self.session_passwords.is_empty() {
            message.push_str(
                " Passwords in URLs are used for the next connect only and are not saved.",
            );
        }
        if count > 0 {
            self.import = ImportState::default();
            self.screen = Screen::List;
            self.notice = Some((false, message));
        } else {
            self.notice = Some((true, message));
        }
    }

    fn run_export(&mut self) {
        let path = self.import.export_path.trim().to_string();
        if path.is_empty() {
            return self.notice = Some((true, "give a file path to export to".into()));
        }
        match config::write_file(std::path::Path::new(&path), &config::render(&self.store)) {
            Ok(()) => {
                self.notice = Some((
                    false,
                    format!(
                        "Exported {} connections to {path}",
                        self.store.connections.len()
                    ),
                ))
            }
            Err(e) => self.notice = Some((true, format!("cannot write {path}: {e}"))),
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Groups
    // -----------------------------------------------------------------------------------------------------------

    fn group_window(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.group_prompt.as_mut() else {
            return;
        };
        let (title, text) = match prompt {
            GroupPrompt::New(text) | GroupPrompt::NewFor { text, .. } => ("New group", text),
            GroupPrompt::Rename { text, .. } => ("Rename group", text),
        };
        let mut ok = false;
        let mut cancel = false;
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let field = ui.add(
                    egui::TextEdit::singleline(text)
                        .hint_text("group name")
                        .desired_width(260.0),
                );
                field.request_focus();
                if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    ok = true;
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("OK").clicked() {
                        ok = true;
                    }
                    if ui.button("Cancel").clicked()
                        || ui.input(|i| i.key_pressed(egui::Key::Escape))
                    {
                        cancel = true;
                    }
                });
            });
        if ok {
            match self.group_prompt.take() {
                Some(GroupPrompt::New(name)) => {
                    let name = name.trim().to_string();
                    if !name.is_empty() && !self.store.all_groups().contains(&name) {
                        self.store.groups.push(name);
                        self.persist();
                    }
                    self.screen = Screen::List;
                }
                Some(GroupPrompt::NewFor { index, text }) => {
                    let name = text.trim().to_string();
                    if !name.is_empty() {
                        if !self.store.all_groups().contains(&name) {
                            self.store.groups.push(name.clone());
                        }
                        if let Some(c) = self.store.connections.get_mut(index) {
                            c.group = name;
                        }
                        self.persist();
                    }
                }
                Some(GroupPrompt::Rename { old, text }) => {
                    let new = text.trim().to_string();
                    if !new.is_empty() && new != old {
                        for g in self.store.groups.iter_mut().filter(|g| **g == old) {
                            *g = new.clone();
                        }
                        for c in self.store.connections.iter_mut().filter(|c| c.group == old) {
                            c.group = new.clone();
                        }
                        self.persist();
                    }
                }
                None => {}
            }
        } else if cancel {
            self.group_prompt = None;
        }
    }
}

/// A titled block of the form.
fn section(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(8.0);
    ui.label(egui::RichText::new(title).strong());
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width().min(700.0));
        body(ui);
    });
}

/// One label and its control(s).
fn row(ui: &mut egui::Ui, label: &str, body: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(110.0, 22.0), Sense::hover());
        ui.painter().text(
            rect.right_center(),
            egui::Align2::RIGHT_CENTER,
            label,
            egui::FontId::proportional(13.0),
            ui.visuals().weak_text_color(),
        );
        body(ui);
    });
}

/// A selectable colour square; `None` is drawn as an empty outline.
fn color_chip(ui: &mut egui::Ui, color: StatusColor, current: &mut StatusColor) {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(34.0, 22.0), Sense::click());
    if let Some([r, g, b]) = color.rgb() {
        ui.painter()
            .rect_filled(rect, 4.0, Color32::from_rgb(r, g, b));
    } else {
        ui.painter().rect_stroke(
            rect,
            4.0,
            egui::Stroke::new(1.0, ui.visuals().weak_text_color()),
            egui::StrokeKind::Inside,
        );
    }
    if *current == color {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            5.0,
            egui::Stroke::new(2.0, ui.visuals().strong_text_color()),
            egui::StrokeKind::Outside,
        );
    }
    if response.on_hover_text(color.key()).clicked() {
        *current = color;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launcher_with(names: &[&str]) -> Launcher {
        let mut store = Store::default();
        for n in names {
            store.connections.push(Saved {
                name: n.to_string(),
                ..Saved::new(Dialect::Postgres)
            });
        }
        Launcher::with_store(store)
    }

    #[test]
    fn the_form_checks_what_the_user_typed() {
        let mut f = Form::new(Saved::new(Dialect::CrateDb));
        assert!(f.build().is_ok());
        f.port = "abc".into();
        assert!(f.build().unwrap_err().contains("port"));
        f.port = "5433".into();
        f.saved.host = "  ".into();
        assert!(f.build().unwrap_err().contains("host"));
        f.saved.host = "db".into();
        f.timeout = "x".into();
        assert!(f.build().unwrap_err().contains("timeout"));
    }

    #[test]
    fn the_form_turns_text_boxes_into_settings() {
        let mut f = Form::new(Saved::new(Dialect::Postgres));
        f.bootstrap = "SET a = 1\n\n  SET b = 2  \n".into();
        f.new_group = " Reports ".into();
        f.saved.tag = " prod ".into();
        f.timeout = "9999".into();
        let s = f.build().unwrap();
        assert_eq!(s.bootstrap, ["SET a = 1", "SET b = 2"]);
        assert_eq!(
            (s.group.as_str(), s.tag.as_str(), s.timeout_secs),
            ("Reports", "prod", 600)
        );
    }

    #[test]
    fn ssh_needs_a_host_and_cannot_be_combined_with_host_name_verification() {
        let mut f = Form::new(Saved::new(Dialect::Postgres));
        f.ssh_enabled = true;
        assert!(f.build().unwrap_err().contains("SSH host"));
        f.saved.ssh = Some(Ssh {
            host: "bastion".into(),
            port: 22,
            user: "me".into(),
            key_file: String::new(),
        });
        f.ssh_port = "2200".into();
        assert_eq!(f.build().unwrap().ssh.unwrap().port, 2200);
        f.saved.ssl = SslMode::VerifyFull;
        assert!(f.build().unwrap_err().contains("REQUIRE"));
    }

    #[test]
    fn saving_a_renamed_connection_keeps_its_place_and_does_not_duplicate() {
        let mut l = launcher_with(&["a", "b", "c"]);
        let mut edited = l.store.connections[1].clone();
        edited.name = "b2".into();
        assert_eq!(l.save_connection(edited, Some("b")), "b2");
        let names: Vec<_> = l
            .store
            .connections
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["a", "b2", "c"]);
    }

    #[test]
    fn renaming_onto_an_existing_name_gets_a_number() {
        let mut l = launcher_with(&["a", "b"]);
        let mut edited = l.store.connections[1].clone();
        edited.name = "a".into();
        assert_eq!(l.save_connection(edited, Some("b")), "a 2");
    }

    #[test]
    fn a_new_connection_with_a_taken_name_gets_a_number() {
        let mut l = launcher_with(&["a"]);
        let n = l.save_connection(
            Saved {
                name: "a".into(),
                ..Saved::new(Dialect::CrateDb)
            },
            None,
        );
        assert_eq!(n, "a 2");
        assert_eq!(l.store.connections.len(), 2);
    }

    #[test]
    fn groups_are_renamed_and_deleted_with_their_connections() {
        let mut l = launcher_with(&["a", "b"]);
        l.store.groups = vec!["Old".into(), "Empty".into()];
        l.store.connections[0].group = "Old".into();
        l.group_prompt = Some(GroupPrompt::Rename {
            old: "Old".into(),
            text: "New".into(),
        });
        // Same steps as the window's OK button.
        if let Some(GroupPrompt::Rename { old, text }) = l.group_prompt.take() {
            for g in l.store.groups.iter_mut().filter(|g| **g == old) {
                *g = text.clone();
            }
            for c in l.store.connections.iter_mut().filter(|c| c.group == old) {
                c.group = text.clone();
            }
        }
        assert_eq!(l.store.all_groups(), ["Empty", "New"]);
        assert_eq!(l.store.connections[0].group, "New");
        l.run_list(ListAction::DeleteGroup("New".into()));
        assert!(l.store.connections[0].group.is_empty());
        assert_eq!(l.store.all_groups(), ["Empty"]);
    }

    #[test]
    fn new_group_from_a_connection_menu_asks_for_a_name_for_that_connection() {
        let mut l = launcher_with(&["a", "b"]);
        l.run_list(ListAction::NewGroup(Some(1)));
        assert!(matches!(
            l.group_prompt,
            Some(GroupPrompt::NewFor { index: 1, .. })
        ));
        l.run_list(ListAction::NewGroup(None));
        assert!(matches!(l.group_prompt, Some(GroupPrompt::New(_))));
    }

    #[test]
    fn saved_passwords_follow_the_connection_and_are_used_to_connect() {
        let dir = std::env::temp_dir().join(format!("dibi-launcher-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut l = launcher_with(&["a"]);
        l.passwords = Some(Box::new(Vault::beside(&dir.join("connections.conf"))));
        assert_eq!(l.take_password("a"), None);
        l.remember_password("a", "pw");
        assert!(l.has_saved_password("a"));
        assert_eq!(
            l.take_password("a").as_deref(),
            Some("pw"),
            "kept, not handed out once"
        );
        assert_eq!(l.take_password("a").as_deref(), Some("pw"));
        // An imported URL password wins once, then the saved one is used again.
        l.session_passwords.insert("a".into(), "url".into());
        assert_eq!(l.take_password("a").as_deref(), Some("url"));
        assert_eq!(l.take_password("a").as_deref(), Some("pw"));
        // A typed password beats a saved one; empty falls back to it.
        assert_eq!(l.password_for("a", "typed").as_deref(), Some("typed"));
        assert_eq!(l.password_for("a", "").as_deref(), Some("pw"));
        // A copy carries the password; deleting the original keeps the copy's.
        l.run_list(ListAction::Duplicate(0));
        assert!(l.has_saved_password("a copy"));
        l.run_list(ListAction::Delete(0));
        assert!(!l.has_saved_password("a"));
        assert!(l.has_saved_password("a copy"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn moving_a_connection_changes_only_its_group() {
        let mut l = launcher_with(&["a", "b"]);
        l.run_list(ListAction::Move(1, "Reports".into()));
        assert_eq!(l.store.connections[1].group, "Reports");
        assert!(l.store.connections[0].group.is_empty());
        assert_eq!(l.store.all_groups(), ["Reports"]);
    }

    #[test]
    fn import_adds_connections_keeps_passwords_for_the_session_only() {
        let mut l = launcher_with(&["app@h:5432"]);
        l.import.text = "postgres://app:s3@h/db\ncrate://c@h2/doc\nbogus".into();
        l.run_import();
        assert_eq!(l.store.connections.len(), 3);
        // The first URL's default name was taken, so it was numbered; its password follows the new name.
        assert_eq!(l.take_password("app@h:5432 2").as_deref(), Some("s3"));
        assert_eq!(l.take_password("app@h:5432 2"), None, "handed out once");
        assert!(
            l.notice
                .as_ref()
                .is_some_and(|(e, t)| !e && t.contains("Skipped 1"))
        );
    }

    #[test]
    fn importing_nothing_is_an_error_not_a_silent_no_op() {
        let mut l = launcher_with(&[]);
        l.run_import();
        assert!(l.notice.as_ref().is_some_and(|(e, _)| *e));
        l.import.text = "bogus".into();
        l.run_import();
        assert!(l.notice.as_ref().is_some_and(|(e, _)| *e));
        assert!(l.store.connections.is_empty());
    }
}
