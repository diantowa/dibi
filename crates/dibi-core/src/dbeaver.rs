//! Reading a DBeaver `data-sources.json` (found in `~/Library/DBeaverData/workspace6/General/.dbeaver/` on
//! macOS, `~/.local/share/DBeaverData/workspace6/General/.dbeaver/` on Linux).
//!
//! Imports what is plain text in that file: name, folder, host, port, database, SSL and the connection type
//! (production becomes a red status colour and confirm mode). Not imported, and why:
//! - **Passwords and, usually, user names**: DBeaver keeps them in `credentials-config.json`, encrypted with
//!   AES-128-CBC. `ring` has no CBC, and a user is better off typing a password once than DiBi carrying a
//!   second cipher. A user name that *is* in the file is used.
//! - **Databases DiBi has no driver for**: reported in [`DbeaverImport::skipped`], not dropped silently.

use crate::config::{SafeMode, Saved, StatusColor, Store};
use crate::json::{self, Value};
use dibi_db::{Dialect, SslMode};

#[derive(Debug, Default)]
pub struct DbeaverImport {
    pub connections: Vec<Saved>,
    /// Folders DBeaver knew about, including empty ones (they become groups).
    pub groups: Vec<String>,
    /// (connection name, reason) for everything that was not imported.
    pub skipped: Vec<(String, String)>,
}

impl DbeaverImport {
    /// Adds the result to a store, renaming a connection whose name is taken. Returns how many were added.
    pub fn merge_into(self, store: &mut Store) -> usize {
        for group in self.groups {
            if !store.groups.contains(&group) {
                store.groups.push(group);
            }
        }
        let added = self.connections.len();
        for saved in self.connections {
            store.add_unique(saved);
        }
        added
    }
}

pub fn parse(text: &str) -> Result<DbeaverImport, String> {
    let root = json::parse(text)?;
    let Some(connections) = root.get("connections").and_then(Value::as_object) else {
        return Err("this is not a DBeaver data-sources.json (no \"connections\")".into());
    };
    let mut out = DbeaverImport::default();
    if let Some(folders) = root.get("folders").and_then(Value::as_object) {
        out.groups = folders.iter().map(|(name, _)| name.clone()).collect();
    }
    for (id, entry) in connections {
        let name = entry
            .get("name")
            .and_then(Value::text)
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| id.clone());
        match convert(entry, &name) {
            Ok(saved) => out.connections.push(saved),
            Err(reason) => out.skipped.push((name, reason)),
        }
    }
    Ok(out)
}

fn convert(entry: &Value, name: &str) -> Result<Saved, String> {
    let provider = entry
        .get("provider")
        .and_then(Value::text)
        .unwrap_or_default();
    let driver = entry
        .get("driver")
        .and_then(Value::text)
        .unwrap_or_default();
    let dialect = dialect_of(&provider, &driver)
        .ok_or_else(|| format!("no DiBi driver for \"{driver}\" ({provider})"))?;
    let config = entry.get("configuration");
    let field = |key: &str| {
        config
            .and_then(|c| c.get(key))
            .and_then(Value::text)
            .filter(|t| !t.is_empty())
    };

    let mut saved = Saved::new(dialect);
    saved.name = name.to_string();
    // A URL-style configuration (`"url": "jdbc:postgresql://host:5432/db"`) is the fallback for missing fields.
    let (url_host, url_port, url_db) = field("url")
        .map(|u| split_jdbc(&u))
        .unwrap_or((None, None, None));
    if let Some(host) = field("host").or(url_host) {
        saved.host = host;
    }
    if let Some(port) = field("port").or(url_port).and_then(|p| p.parse().ok()) {
        saved.port = port;
    }
    if let Some(db) = field("database").or(url_db) {
        saved.database = db;
    }
    if let Some(user) = field("user") {
        saved.user = user;
    }
    if let Some(folder) = entry.get("folder").and_then(Value::text) {
        // DBeaver nests folders as "Parent/Child"; DiBi has one level, so the last part is the group.
        saved.group = folder.rsplit('/').next().unwrap_or(&folder).to_string();
    }
    if field("ssl").or_else(|| property(config, "ssl")).as_deref() == Some("true") {
        saved.ssl = SslMode::Require;
    }
    // DBeaver connection types: dev, test, prod. Production is the one that must look and behave differently.
    match field("type").as_deref() {
        Some("prod") => {
            saved.color = StatusColor::Red;
            saved.safe_mode = SafeMode::Confirm;
        }
        Some("test") => saved.color = StatusColor::Orange,
        Some("dev") => saved.color = StatusColor::Green,
        _ => {}
    }
    if entry.get("read-only").and_then(Value::text).as_deref() == Some("true") {
        saved.safe_mode = SafeMode::ReadOnly;
    }
    Ok(saved)
}

/// A driver property from `configuration.properties` (DBeaver keeps JDBC properties there).
fn property(config: Option<&Value>, key: &str) -> Option<String> {
    config?.get("properties")?.get(key)?.text()
}

fn dialect_of(provider: &str, driver: &str) -> Option<Dialect> {
    let text = format!("{provider} {driver}").to_lowercase();
    if text.contains("cratedb") || text.contains("crate") {
        Some(Dialect::CrateDb)
    } else if text.contains("postgres") {
        Some(Dialect::Postgres)
    } else {
        None
    }
}

/// `jdbc:postgresql://host:5432/db?x=y` into (host, port, database); every part optional.
fn split_jdbc(url: &str) -> (Option<String>, Option<String>, Option<String>) {
    let Some((_, rest)) = url.split_once("://") else {
        return (None, None, None);
    };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let database = path.split(['?', ';']).next().filter(|d| !d.is_empty());
    // CrateDB's JDBC URL may list several hosts: take the first.
    let first = authority.split(',').next().unwrap_or("");
    let (host, port) = match first.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => (h, Some(p)),
        _ => (first, None),
    };
    (
        Some(host.trim_matches(['[', ']']).to_string()).filter(|h| !h.is_empty()),
        port.map(str::to_string),
        database.map(str::to_string),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "folders": {"Production": {}, "Empty": {}},
      "connections": {
        "postgres-jdbc-1": {
          "provider": "postgresql", "driver": "postgres-jdbc", "name": "Orders DB", "folder": "Production",
          "configuration": {"host": "db.example.com", "port": "5433", "database": "orders", "type": "prod",
                            "user": "app", "properties": {"ssl": "true"}}
        },
        "cratedb-2": {
          "provider": "generic", "driver": "cratedb", "name": "Metrics",
          "configuration": {"url": "jdbc:crate://node1:5432,node2:5432/doc?x=1", "type": "dev"}
        },
        "mysql-3": {
          "provider": "mysql", "driver": "mysql8", "name": "Legacy",
          "configuration": {"host": "old"}
        }
      }
    }"#;

    #[test]
    fn imports_what_dibi_has_a_driver_for_and_reports_the_rest() {
        let r = parse(SAMPLE).unwrap();
        assert_eq!(r.connections.len(), 2);
        assert_eq!(r.skipped.len(), 1);
        assert_eq!(r.skipped[0].0, "Legacy");
        assert!(r.skipped[0].1.contains("mysql8"));
        assert_eq!(r.groups, ["Production", "Empty"]);

        let pg = &r.connections[0];
        assert_eq!(pg.name, "Orders DB");
        assert_eq!(pg.dialect, Dialect::Postgres);
        assert_eq!((pg.host.as_str(), pg.port), ("db.example.com", 5433));
        assert_eq!(
            (pg.database.as_str(), pg.user.as_str(), pg.group.as_str()),
            ("orders", "app", "Production")
        );
        assert_eq!(pg.ssl, SslMode::Require);
        assert_eq!(
            pg.safe_mode,
            SafeMode::Confirm,
            "production asks before it writes"
        );
        assert_eq!(pg.color, StatusColor::Red);

        let crate_db = &r.connections[1];
        assert_eq!(crate_db.dialect, Dialect::CrateDb);
        assert_eq!(
            (
                crate_db.host.as_str(),
                crate_db.port,
                crate_db.database.as_str()
            ),
            ("node1", 5432, "doc")
        );
        assert_eq!(crate_db.color, StatusColor::Green);
    }

    #[test]
    fn merging_keeps_names_unique_and_groups_once() {
        let mut store = Store::default();
        store.groups.push("Production".into());
        let mut taken = Saved::new(Dialect::Postgres);
        taken.name = "Orders DB".into();
        store.connections.push(taken);
        let added = parse(SAMPLE).unwrap().merge_into(&mut store);
        assert_eq!(added, 2);
        assert_eq!(store.connections.len(), 3);
        let names: Vec<&str> = store.connections.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names.iter().filter(|n| **n == "Orders DB").count(),
            1,
            "{names:?}"
        );
        assert_eq!(store.groups, ["Production", "Empty"]);
    }

    #[test]
    fn a_file_that_is_not_data_sources_is_refused_with_a_reason() {
        assert!(parse("{}").unwrap_err().contains("data-sources.json"));
        assert!(parse("not json").unwrap_err().contains("JSON error"));
    }

    #[test]
    fn jdbc_urls_split_into_host_port_and_database() {
        assert_eq!(
            split_jdbc("jdbc:postgresql://h:5432/db?ssl=true"),
            (Some("h".into()), Some("5432".into()), Some("db".into()))
        );
        assert_eq!(
            split_jdbc("jdbc:postgresql://[::1]:5432/"),
            (Some("::1".into()), Some("5432".into()), None)
        );
        assert_eq!(
            split_jdbc("jdbc:postgresql://justhost"),
            (Some("justhost".into()), None, None)
        );
        assert_eq!(split_jdbc("nonsense"), (None, None, None));
    }
}
