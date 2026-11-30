//! Saved connections and groups: a small hand-written text file, so the app needs no serialization crate.
//!
//! Passwords are never written here; saved ones are in the encrypted vault (`vault.rs`).
//!
//! ```text
//! [group:Production]            <- a group; empty ones are kept too
//!
//! [local crate]
//! driver = cratedb
//! host = localhost
//! port = 5433
//! user = crate
//! database = doc
//! group = Production
//! tag = analytics
//! color = green
//! safe_mode = confirm           <- silent | confirm | readonly
//! ssl = prefer                  <- disable | prefer | require | verify-full
//! ca_file = /path/ca.pem
//! ssh_host = bastion.example.com
//! ssh_port = 22
//! ssh_user = me
//! ssh_key = /home/me/.ssh/id_ed25519
//! timeout = 10
//! bootstrap = SET search_path TO app     <- one line per statement, run after connecting
//! ```

use std::path::PathBuf;

use dibi_db::{Dialect, SslMode};

/// A colour chosen to tell connections apart at a glance (green for local, red for production).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusColor {
    #[default]
    None,
    Green,
    Gray,
    Blue,
    Orange,
    Red,
}

impl StatusColor {
    pub const ALL: [StatusColor; 6] = [
        StatusColor::None,
        StatusColor::Green,
        StatusColor::Gray,
        StatusColor::Blue,
        StatusColor::Orange,
        StatusColor::Red,
    ];

    pub fn key(self) -> &'static str {
        match self {
            StatusColor::None => "none",
            StatusColor::Green => "green",
            StatusColor::Gray => "gray",
            StatusColor::Blue => "blue",
            StatusColor::Orange => "orange",
            StatusColor::Red => "red",
        }
    }

    pub fn from_key(text: &str) -> StatusColor {
        Self::ALL
            .into_iter()
            .find(|c| c.key().eq_ignore_ascii_case(text.trim()))
            .unwrap_or_default()
    }

    /// RGB for drawing; `None` has no colour.
    pub fn rgb(self) -> Option<[u8; 3]> {
        match self {
            StatusColor::None => None,
            StatusColor::Green => Some([52, 140, 70]),
            StatusColor::Gray => Some([110, 112, 118]),
            StatusColor::Blue => Some([40, 90, 160]),
            StatusColor::Orange => Some([176, 130, 60]),
            StatusColor::Red => Some([170, 40, 30]),
        }
    }
}

/// How careful a connection is about changing data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SafeMode {
    /// Send everything straight to the server.
    #[default]
    Silent,
    /// Ask before anything that changes data runs, showing the SQL.
    Confirm,
    /// Refuse anything that changes data. On PostgreSQL the server enforces it too.
    ReadOnly,
}

impl SafeMode {
    pub const ALL: [SafeMode; 3] = [SafeMode::Silent, SafeMode::Confirm, SafeMode::ReadOnly];

    pub fn key(self) -> &'static str {
        match self {
            SafeMode::Silent => "silent",
            SafeMode::Confirm => "confirm",
            SafeMode::ReadOnly => "readonly",
        }
    }

    pub fn from_key(text: &str) -> SafeMode {
        Self::ALL
            .into_iter()
            .find(|m| m.key().eq_ignore_ascii_case(text.trim()))
            .unwrap_or_default()
    }

    pub fn label(self) -> &'static str {
        match self {
            SafeMode::Silent => "Silent: send queries without asking",
            SafeMode::Confirm => "Confirm: ask before every change",
            SafeMode::ReadOnly => "Read-only: refuse every change",
        }
    }
}

/// The jump host for "Over SSH". Authentication is by key or agent only: the tunnel is the system `ssh`
/// started without a terminal, so it cannot ask for a password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ssh {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Private key file; empty means "whatever ssh and the agent offer".
    pub key_file: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub name: String,
    pub dialect: Dialect,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub database: String,
    /// Empty means "not in a group".
    pub group: String,
    pub tag: String,
    pub color: StatusColor,
    pub safe_mode: SafeMode,
    pub ssl: SslMode,
    pub ca_file: String,
    pub ssh: Option<Ssh>,
    pub timeout_secs: u64,
    /// SQL run once after connecting, one statement per entry.
    pub bootstrap: Vec<String>,
}

impl Saved {
    /// A connection for a driver with its usual defaults.
    pub fn new(dialect: Dialect) -> Self {
        // What a new connection starts with is the driver's to say.
        let defaults = dibi_db::for_dialect(dialect).map(|d| d.defaults());
        let (port, user, database) =
            defaults.map_or((5432, "", ""), |d| (d.port, d.user, d.database));
        Self {
            name: String::new(),
            dialect,
            host: "localhost".into(),
            port,
            user: user.into(),
            database: database.into(),
            group: String::new(),
            tag: String::new(),
            color: StatusColor::None,
            safe_mode: SafeMode::Silent,
            ssl: SslMode::Prefer,
            ca_file: String::new(),
            ssh: None,
            timeout_secs: 10,
            bootstrap: Vec::new(),
        }
    }

    /// `user@host:port`, used as the name when none was given.
    pub fn default_name(&self) -> String {
        let user = if self.user.is_empty() {
            String::new()
        } else {
            format!("{}@", self.user)
        };
        format!("{user}{}:{}", self.host, self.port)
    }
}

/// Everything in the file: connections in order, and the groups (including empty ones).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Store {
    pub connections: Vec<Saved>,
    pub groups: Vec<String>,
}

impl Store {
    /// The groups to show: those that were created and those a connection mentions, sorted, without repeats.
    pub fn all_groups(&self) -> Vec<String> {
        let mut groups = self.groups.clone();
        for c in &self.connections {
            if !c.group.is_empty() && !groups.contains(&c.group) {
                groups.push(c.group.clone());
            }
        }
        groups.sort_by_key(|g| g.to_lowercase());
        groups.dedup();
        groups
    }

    /// Adds a connection, renaming it ("name 2", "name 3", ...) if the name is taken, and returns the final name.
    pub fn add_unique(&mut self, mut saved: Saved) -> String {
        if saved.name.trim().is_empty() {
            saved.name = saved.default_name();
        }
        let base = saved.name.clone();
        let mut n = 2;
        while self.connections.iter().any(|c| c.name == saved.name) {
            saved.name = format!("{base} {n}");
            n += 1;
        }
        let name = saved.name.clone();
        self.connections.push(saved);
        name
    }
}

/// `$XDG_CONFIG_HOME/dibi/connections.conf`, else `~/.config/dibi/connections.conf`
/// (`%APPDATA%\dibi\connections.conf` on Windows).
pub fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("dibi").join("connections.conf"))
}

/// `settings.conf` next to the connections file: preferences of the app itself, one `key = value` per line.
fn settings_path() -> Option<PathBuf> {
    path().map(|p| p.with_file_name("settings.conf"))
}

/// The rows-per-load choice; `None` is automatic (sized by the width of the table).
pub fn load_rows_per_load() -> Option<u64> {
    let text = std::fs::read_to_string(settings_path()?).ok()?;
    parse_rows_per_load(&text)
}

pub fn parse_rows_per_load(text: &str) -> Option<u64> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == "rows_per_load")
        .and_then(|(_, v)| v.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
}

pub fn save_rows_per_load(rows: Option<u64>) {
    let Some(path) = settings_path() else { return };
    let value = rows.map_or("auto".to_string(), |n| n.to_string());
    // Best effort: a preference that cannot be saved is asked again next time, never an error on screen.
    let _ = write_file(&path, &format!("rows_per_load = {value}\n"));
}

pub fn load() -> Store {
    path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|text| parse(&text))
        .unwrap_or_default()
}

/// Writes next to the file and renames, so a crash never leaves half a file; mode 0600 on Unix.
pub fn write_file(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    write_bytes(path, text.as_bytes())
}

/// `write_file` for data that is not text (the password vault and its key). The temporary file is created
/// with mode 0600, so the contents are never readable by others, not even for a moment.
pub fn write_bytes(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    // Hostnames, users and key paths are not secrets, but nobody else on the machine needs them.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    // A leftover temporary file from a crash may have had other permissions.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(tmp, path)
}

/// The id the config file uses for a driver.
fn driver_name(d: Dialect) -> &'static str {
    dibi_db::for_dialect(d).map_or("unknown", |driver| driver.id())
}

/// Values are one line; anything that could break the format is flattened.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn render(store: &Store) -> String {
    let mut out = String::new();
    for group in store.all_groups() {
        let group = clean(&group).replace(['[', ']'], "");
        out.push_str(&format!("[group:{group}]\n\n"));
    }
    for s in &store.connections {
        let name = clean(&s.name).replace(['[', ']'], "");
        out.push_str(&format!(
            "[{name}]\ndriver = {}\nhost = {}\nport = {}\nuser = {}\ndatabase = {}\n",
            driver_name(s.dialect),
            clean(&s.host),
            s.port,
            clean(&s.user),
            clean(&s.database),
        ));
        let optional = [
            ("group", clean(&s.group)),
            ("tag", clean(&s.tag)),
            ("ca_file", clean(&s.ca_file)),
        ];
        for (key, value) in optional {
            if !value.is_empty() {
                out.push_str(&format!("{key} = {value}\n"));
            }
        }
        if s.color != StatusColor::None {
            out.push_str(&format!("color = {}\n", s.color.key()));
        }
        if s.safe_mode != SafeMode::Silent {
            out.push_str(&format!("safe_mode = {}\n", s.safe_mode.key()));
        }
        out.push_str(&format!("ssl = {}\n", s.ssl.key()));
        if let Some(ssh) = &s.ssh {
            out.push_str(&format!(
                "ssh_host = {}\nssh_port = {}\nssh_user = {}\n",
                clean(&ssh.host),
                ssh.port,
                clean(&ssh.user)
            ));
            if !ssh.key_file.trim().is_empty() {
                out.push_str(&format!("ssh_key = {}\n", clean(&ssh.key_file)));
            }
        }
        if s.timeout_secs != 10 {
            out.push_str(&format!("timeout = {}\n", s.timeout_secs));
        }
        for statement in s
            .bootstrap
            .iter()
            .map(|b| clean(b))
            .filter(|b| !b.is_empty())
        {
            out.push_str(&format!("bootstrap = {statement}\n"));
        }
        out.push('\n');
    }
    out
}

pub fn parse(text: &str) -> Store {
    let mut store = Store::default();
    // Whether the section being read is a connection (as opposed to a group header).
    let mut in_connection = false;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if let Some(group) = name.strip_prefix("group:") {
                let group = group.trim();
                if !group.is_empty() && !store.groups.iter().any(|g| g == group) {
                    store.groups.push(group.to_string());
                }
                in_connection = false;
            } else {
                store.connections.push(Saved {
                    name: name.trim().to_string(),
                    ..Saved::new(Dialect::Postgres)
                });
                // A section without a driver line is read as PostgreSQL on localhost with no user.
                let last = store.connections.last_mut().expect("just pushed");
                last.user.clear();
                last.database.clear();
                in_connection = true;
            }
        } else if let (true, Some(current), Some((key, value))) = (
            in_connection,
            store.connections.last_mut(),
            line.split_once('='),
        ) {
            let value = value.trim();
            match key.trim() {
                // An unknown driver id keeps the default (PostgreSQL) instead of dropping the connection.
                "driver" => {
                    if let Some(driver) = dibi_db::driver_by_id(&value.to_ascii_lowercase()) {
                        current.dialect = driver.dialect();
                    }
                }
                "host" => current.host = value.to_string(),
                "port" => current.port = value.parse().unwrap_or(current.port),
                "user" => current.user = value.to_string(),
                "database" => current.database = value.to_string(),
                "group" => current.group = value.to_string(),
                "tag" => current.tag = value.to_string(),
                "color" => current.color = StatusColor::from_key(value),
                "safe_mode" => current.safe_mode = SafeMode::from_key(value),
                "ssl" => current.ssl = SslMode::from_key(value).unwrap_or_default(),
                "ca_file" => current.ca_file = value.to_string(),
                "timeout" => current.timeout_secs = value.parse().unwrap_or(10),
                "bootstrap" => current.bootstrap.push(value.to_string()),
                key @ ("ssh_host" | "ssh_port" | "ssh_user" | "ssh_key") => {
                    let ssh = current.ssh.get_or_insert(Ssh {
                        host: String::new(),
                        port: 22,
                        user: String::new(),
                        key_file: String::new(),
                    });
                    match key {
                        "ssh_host" => ssh.host = value.to_string(),
                        "ssh_port" => ssh.port = value.parse().unwrap_or(22),
                        "ssh_user" => ssh.user = value.to_string(),
                        _ => ssh.key_file = value.to_string(),
                    }
                }
                _ => {}
            }
        }
    }
    store.connections.retain(|s| !s.name.is_empty());
    // An ssh block without a host is not a tunnel.
    for c in &mut store.connections {
        if c.ssh.as_ref().is_some_and(|s| s.host.is_empty()) {
            c.ssh = None;
        }
    }
    store
}

// ---------------------------------------------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------------------------------------------

/// What an import produced: the connections, any passwords found in URLs (kept for the session only), and
/// the lines that could not be read.
#[derive(Debug, Default)]
pub struct Imported {
    pub connections: Vec<Saved>,
    pub passwords: Vec<(String, String)>,
    pub groups: Vec<String>,
    pub skipped: Vec<String>,
}

/// Reads connections from text: either this app's own file format, or one connection URL per line
/// (`postgresql://user:pass@host:5432/db?sslmode=require`, `cratedb://...`, and JDBC-style
/// `jdbc:postgresql://host:5432/db?user=u&password=p` as DBeaver shows them).
pub fn import(text: &str) -> Imported {
    let mut out = Imported::default();
    if text.lines().any(|l| l.trim_start().starts_with('[')) {
        let store = parse(text);
        out.connections = store.connections;
        out.groups = store.groups;
        return out;
    }
    for line in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        match parse_url(line) {
            Ok((saved, password)) => {
                if let Some(p) = password {
                    out.passwords.push((saved.name.clone(), p));
                }
                out.connections.push(saved);
            }
            Err(reason) => out.skipped.push(format!("{line}  ({reason})")),
        }
    }
    out
}

/// Decodes `%41`-style escapes. `+` is left alone: it is only a space in query strings, handled there.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// One connection URL into a [`Saved`] and its password, if the URL carries one.
pub fn parse_url(text: &str) -> Result<(Saved, Option<String>), String> {
    let mut rest = text.trim();
    // JDBC prefix: jdbc:postgresql://..., jdbc:crate://...
    rest = rest.strip_prefix("jdbc:").unwrap_or(rest);
    let (scheme, after) = rest.split_once("://").ok_or("not a URL (no ://)")?;
    let scheme = scheme.to_ascii_lowercase();
    let dialect = dibi_db::drivers()
        .into_iter()
        .find(|d| d.url_schemes().contains(&scheme.as_str()))
        .map(|d| d.dialect())
        .ok_or_else(|| format!("unsupported scheme '{scheme}'"))?;
    let mut saved = Saved::new(dialect);
    saved.user.clear();
    saved.database.clear();

    let (authority_path, query) = after.split_once('?').unwrap_or((after, ""));
    let (authority, path) = authority_path
        .split_once('/')
        .unwrap_or((authority_path, ""));
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    let mut password = None;
    if let Some(info) = userinfo {
        let (user, pass) = info
            .split_once(':')
            .map_or((info, None), |(u, p)| (u, Some(p)));
        saved.user = percent_decode(user);
        password = pass.map(percent_decode).filter(|p| !p.is_empty());
    }
    // host, host:port, [::1], [::1]:port
    let (host, port) = if let Some(inner) = hostport.strip_prefix('[') {
        let (h, tail) = inner.split_once(']').ok_or("unterminated [ in the host")?;
        (h.to_string(), tail.strip_prefix(':'))
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p)),
            None => (hostport.to_string(), None),
        }
    };
    if host.is_empty() {
        return Err("no host".into());
    }
    saved.host = percent_decode(&host);
    if let Some(p) = port.filter(|p| !p.is_empty()) {
        saved.port = p.parse().map_err(|_| format!("bad port '{p}'"))?;
    }
    saved.database = percent_decode(path.trim_end_matches('/'));
    if saved.database.is_empty() {
        saved.database = Saved::new(dialect).database;
    }

    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = percent_decode(&value.replace('+', " "));
        match key.to_ascii_lowercase().as_str() {
            "sslmode" | "ssl_mode" => saved.ssl = SslMode::from_key(&value).unwrap_or_default(),
            "ssl" if value.eq_ignore_ascii_case("true") => saved.ssl = SslMode::Require,
            "sslrootcert" => saved.ca_file = value,
            "user" => saved.user = value,
            "password" => password = Some(value).filter(|p| !p.is_empty()),
            "connect_timeout" | "connecttimeout" => {
                saved.timeout_secs = value.parse().unwrap_or(10)
            }
            _ => {}
        }
    }
    saved.name = saved.default_name();
    Ok((saved, password))
}

#[cfg(test)]
mod tests {
    #[test]
    fn rows_per_load_reads_a_number_and_treats_anything_else_as_automatic() {
        use super::parse_rows_per_load as parse;
        assert_eq!(parse("rows_per_load = 500\n"), Some(500));
        assert_eq!(parse("other = 1\nrows_per_load=2000"), Some(2000));
        assert_eq!(parse("rows_per_load = auto"), None);
        assert_eq!(parse("rows_per_load = 0"), None);
        assert_eq!(parse(""), None);
    }

    use super::*;

    fn full() -> Saved {
        Saved {
            name: "local crate".into(),
            dialect: Dialect::CrateDb,
            host: "localhost".into(),
            port: 5433,
            user: "crate".into(),
            database: "doc".into(),
            group: "Production".into(),
            tag: "analytics".into(),
            color: StatusColor::Red,
            safe_mode: SafeMode::ReadOnly,
            ssl: SslMode::VerifyFull,
            ca_file: "/etc/ca.pem".into(),
            ssh: Some(Ssh {
                host: "bastion".into(),
                port: 2222,
                user: "me".into(),
                key_file: "/home/me/.ssh/id".into(),
            }),
            timeout_secs: 30,
            bootstrap: vec!["SET search_path TO app".into(), "SET x = 1".into()],
        }
    }

    #[test]
    fn every_setting_survives_a_round_trip() {
        let store = Store {
            connections: vec![
                full(),
                Saved {
                    name: "plain".into(),
                    ..Saved::new(Dialect::Postgres)
                },
            ],
            groups: vec!["Production".into(), "Empty one".into()],
        };
        let back = parse(&render(&store));
        assert_eq!(back.connections, store.connections);
        assert_eq!(back.all_groups(), ["Empty one", "Production"]);
    }

    #[test]
    fn newlines_cannot_forge_a_second_connection() {
        let mut evil = full();
        evil.host = "h\n[evil]\nhost = attacker".into();
        evil.bootstrap = vec!["SELECT 1\n[evil2]".into()];
        let back = parse(&render(&Store {
            connections: vec![evil],
            groups: vec![],
        }));
        assert_eq!(back.connections.len(), 1);
        assert_eq!(back.connections[0].name, "local crate");
    }

    #[test]
    fn ignores_comments_unknown_keys_and_bad_values() {
        let back = parse(
            "# note\n[a]\nport = nope\nfoo = bar\nuser = u\nssl = whatever\ncolor = pink\nsafe_mode = ?\n",
        );
        assert_eq!(back.connections.len(), 1);
        let a = &back.connections[0];
        assert_eq!((a.port, a.user.as_str()), (5432, "u"));
        assert_eq!(
            (a.ssl, a.color, a.safe_mode),
            (SslMode::Prefer, StatusColor::None, SafeMode::Silent)
        );
    }

    #[test]
    fn a_group_header_is_not_a_connection_and_keys_after_it_are_ignored() {
        let back = parse("[group:G]\nhost = nothing\n[c]\nhost = real\n");
        assert_eq!(back.groups, ["G"]);
        assert_eq!(back.connections.len(), 1);
        assert_eq!(back.connections[0].host, "real");
    }

    #[test]
    fn an_empty_ssh_block_is_not_a_tunnel() {
        let back = parse("[c]\nssh_port = 22\n");
        assert!(back.connections[0].ssh.is_none());
    }

    #[test]
    fn password_is_never_rendered() {
        assert!(
            !render(&Store {
                connections: vec![full()],
                groups: vec![]
            })
            .to_lowercase()
            .contains("password")
        );
    }

    #[test]
    fn duplicate_names_get_a_number() {
        let mut store = Store::default();
        assert_eq!(
            store.add_unique(Saved {
                name: "x".into(),
                ..Saved::new(Dialect::Postgres)
            }),
            "x"
        );
        assert_eq!(
            store.add_unique(Saved {
                name: "x".into(),
                ..Saved::new(Dialect::Postgres)
            }),
            "x 2"
        );
        assert_eq!(
            store.add_unique(Saved {
                name: "x".into(),
                ..Saved::new(Dialect::Postgres)
            }),
            "x 3"
        );
        let unnamed = store.add_unique(Saved::new(Dialect::CrateDb));
        assert_eq!(unnamed, "crate@localhost:5432");
    }

    #[test]
    fn urls_become_connections() {
        let (c, p) = parse_url(
            "postgresql://app:p%40ss@db.example.com:6543/sales?sslmode=require&connect_timeout=5",
        )
        .unwrap();
        assert_eq!(
            (
                c.dialect,
                c.host.as_str(),
                c.port,
                c.user.as_str(),
                c.database.as_str()
            ),
            (Dialect::Postgres, "db.example.com", 6543, "app", "sales")
        );
        assert_eq!(
            (p.as_deref(), c.ssl, c.timeout_secs),
            (Some("p@ss"), SslMode::Require, 5)
        );
        assert_eq!(c.name, "app@db.example.com:6543");

        let (c, p) = parse_url("cratedb://crate@10.0.0.7/").unwrap();
        assert_eq!(
            (c.dialect, c.port, c.database.as_str(), p),
            (Dialect::CrateDb, 5432, "doc", None)
        );

        let (c, _) = parse_url("postgres://[::1]:5433/x").unwrap();
        assert_eq!((c.host.as_str(), c.port), ("::1", 5433));
    }

    #[test]
    fn jdbc_urls_as_dbeaver_shows_them_are_read() {
        let (c, p) = parse_url(
            "jdbc:postgresql://host.example:5432/app?user=me&password=s3cret&sslmode=verify-full",
        )
        .unwrap();
        assert_eq!(
            (c.user.as_str(), p.as_deref(), c.ssl),
            ("me", Some("s3cret"), SslMode::VerifyFull)
        );
        let (c, _) = parse_url("jdbc:crate://crate.example:5432/").unwrap();
        assert_eq!(c.dialect, Dialect::CrateDb);
    }

    #[test]
    fn bad_urls_say_why() {
        assert!(parse_url("not a url").is_err());
        assert!(
            parse_url("mysql://h/db")
                .unwrap_err()
                .contains("unsupported")
        );
        assert!(
            parse_url("postgres://:5432/db")
                .unwrap_err()
                .contains("no host")
        );
        assert!(
            parse_url("postgres://h:99999999/db")
                .unwrap_err()
                .contains("port")
        );
    }

    #[test]
    fn import_reads_urls_and_the_native_format() {
        let urls = import("# my servers\npostgres://a@h1/db1\n\nbogus\ncrate://c@h2:5433/doc\n");
        assert_eq!(urls.connections.len(), 2);
        assert_eq!(urls.skipped.len(), 1);
        let native = import(&render(&Store {
            connections: vec![full()],
            groups: vec!["G".into()],
        }));
        assert_eq!(native.connections, vec![full()]);
        // The file lists every group, including the one the connection itself names.
        assert!(
            native.groups.contains(&"G".to_string())
                && native.groups.contains(&"Production".to_string())
        );
    }

    #[test]
    fn a_url_password_is_returned_for_the_session_not_stored() {
        let imported = import("postgres://u:secret@h/db");
        assert_eq!(imported.passwords.len(), 1);
        assert!(
            !render(&Store {
                connections: imported.connections,
                groups: vec![]
            })
            .contains("secret")
        );
    }
}
