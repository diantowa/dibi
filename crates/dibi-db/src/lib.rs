//! Database connections for DiBi.
//!
//! Both PostgreSQL and CrateDB speak PostgreSQL wire protocol v3. Dialect differences
//! (default schema, catalog queries, identifier rules) live in this crate, not in the UI.

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail, ensure};
use futures_util::TryStreamExt;
pub use tokio_postgres::CancelToken;
use tokio_postgres::{Client, Config, NoTls, SimpleQueryMessage};

mod driver;
mod drivers;
mod edit;
mod filter;
mod meta;
mod tls;
pub use driver::{
    Defaults, Driver, Explorer, Fut, Icon, Object, ObjectKind, Open, by_id as driver_by_id,
    drivers, for_dialect,
};
pub use edit::{Applied, Cell, Change, Columns, RowKey};
pub use filter::validate_filter;
pub use meta::{ColumnInfo, Identity, TableInfo, value_sql};
pub use tls::SslMode;

/// Which server dialect a connection talks to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    Postgres,
    CrateDb,
}

impl Dialect {
    /// Whether `INSERT ... DEFAULT VALUES` is accepted. CrateDB's grammar has no such form.
    pub fn supports_default_values(self) -> bool {
        matches!(self, Dialect::Postgres)
    }

    /// Whether the server rolls back a failed batch of writes. CrateDB has no transactions.
    pub fn transactional(self) -> bool {
        matches!(self, Dialect::Postgres)
    }

    /// The schema a new connection starts in when none is named.
    pub fn default_schema(self) -> &'static str {
        match self {
            Dialect::Postgres => "public",
            Dialect::CrateDb => "doc",
        }
    }
}

/// Connection settings. The password is held only in memory; storing it is the caller's job (the OS keyring).
#[derive(Clone, Debug)]
pub struct Profile {
    pub name: String,
    pub dialect: Dialect,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Option<String>,
    /// PostgreSQL database name. For CrateDB it is the default schema (`doc`).
    pub database: String,
    pub ssl: SslMode,
    /// PEM file with extra trusted roots, used by [`SslMode::VerifyFull`].
    pub ca_file: Option<String>,
    /// Seconds to wait for the server when connecting.
    pub connect_timeout_secs: u64,
    /// Ask the server to refuse writes for this session (PostgreSQL). CrateDB has no such setting, so the
    /// app also enforces it.
    pub read_only: bool,
    /// Statements run once after connecting (for example `SET search_path TO app`).
    pub bootstrap: Vec<String>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            name: String::new(),
            dialect: Dialect::Postgres,
            host: "localhost".into(),
            port: 5432,
            user: String::new(),
            password: None,
            database: String::new(),
            ssl: SslMode::default(),
            ca_file: None,
            connect_timeout_secs: 10,
            read_only: false,
            bootstrap: Vec::new(),
        }
    }
}

/// Result of a query, with rows already capped to the caller's limit.
#[derive(Debug, Default)]
pub struct QueryResult {
    pub columns: Vec<String>,
    /// Text cells. `None` is SQL NULL.
    pub rows: Vec<Vec<Option<String>>>,
    /// True when the server returned more rows than were kept.
    pub truncated: bool,
    /// Rows counted by the server for non-SELECT statements.
    pub rows_affected: Option<u64>,
    pub elapsed: Duration,
    /// Cells (row, column) that were longer than the cell cap and were cut. They must not be written back.
    pub clipped: std::collections::HashSet<(usize, usize)>,
    /// Per-row version data read beside the cells (CrateDB only). Empty unless a table page asked for it.
    pub row_meta: Vec<RowMeta>,
}

/// CrateDB's hidden row columns, read so a later update can prove the row is unchanged.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowMeta {
    /// `_id`. Only read for tables without a primary key.
    pub row_id: Option<String>,
    pub seq_no: Option<String>,
    pub primary_term: Option<String>,
}

/// One statement the connection ran, for the log window.
#[derive(Clone, Debug)]
pub struct LogEntry {
    pub at: std::time::SystemTime,
    /// The statement, cut to [`LOG_SQL_CAP`] bytes.
    pub sql: String,
    pub elapsed: Duration,
    /// Rows kept, when it succeeded.
    pub rows: Option<usize>,
    /// The server's message, when it failed.
    pub error: Option<String>,
}

/// Longest statement text kept in the log; a bulk `INSERT` would otherwise fill it.
pub const LOG_SQL_CAP: usize = 4096;
/// Entries kept between two reads of the log.
const LOG_KEEP: usize = 500;

/// Where a table page starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Position {
    /// Skip this many rows. Slow deep into a big table; the only option without a primary key.
    Offset(u64),
    /// The first rows by primary key.
    First,
    /// The last rows by primary key.
    Last,
    /// The rows after this primary key (one value per key column, in key order).
    After(Vec<Cell>),
    /// The rows before this primary key.
    Before(Vec<Cell>),
    /// The rows from this primary key on, including it: reloads a page after a save.
    At(Vec<Cell>),
}

/// One page to read: see [`Connection::read_page`].
pub struct PageRequest<'a> {
    pub schema: &'a str,
    pub table: &'a str,
    pub info: &'a TableInfo,
    /// Columns to read, or `None` for all. On a table with hundreds of columns reading fewer is much
    /// cheaper. The primary key is always read as well.
    pub columns: Option<&'a [String]>,
    pub position: Position,
    pub limit: u64,
    /// A `WHERE` condition typed by the user; see [`validate_filter`]. Combines with paging.
    pub filter: Option<&'a str>,
    /// Sort order. Empty means primary key order. A sorted page is read by offset, because a keyset
    /// position only exists for the primary key; the primary key is added as the last sort key so ties
    /// stay in a stable order.
    pub sort: &'a [SortKey],
}

/// One column to sort by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SortKey {
    pub column: String,
    pub descending: bool,
}

/// `(a > x) OR (a = x AND b > y) ...`: rows strictly after (or before) a key.
///
/// CrateDB has no row-value comparison, so a compound key is expanded by hand. `op` is `>` or `<`.
fn key_after(pk: &[String], key: &[Cell], op: &str) -> Result<String> {
    ensure!(
        pk.len() == key.len() && !pk.is_empty(),
        "key does not match the primary key columns"
    );
    let value = |v: &Cell| match v {
        Some(text) => Ok(literal(text)),
        None => bail!("a primary key value is NULL"),
    };
    let mut alternatives = Vec::new();
    for i in 0..pk.len() {
        let mut parts = Vec::new();
        for j in 0..i {
            parts.push(format!("{} = {}", quote_ident(&pk[j]), value(&key[j])?));
        }
        parts.push(format!("{} {op} {}", quote_ident(&pk[i]), value(&key[i])?));
        alternatives.push(format!("({})", parts.join(" AND ")));
    }
    Ok(alternatives.join(" OR "))
}

/// Rows from a key on, including the key itself: the rows after it, or the row equal to it.
fn key_from(pk: &[String], key: &[Cell]) -> Result<String> {
    let after = key_after(pk, key, ">")?;
    let equal = pk
        .iter()
        .zip(key)
        .map(|(c, v)| match v {
            Some(text) => Ok(format!("{} = {}", quote_ident(c), literal(text))),
            None => bail!("a primary key value is NULL"),
        })
        .collect::<Result<Vec<_>>>()?
        .join(" AND ");
    Ok(format!("{after} OR ({equal})"))
}

/// Turns a driver error into one that carries the server's own message.
///
/// `tokio_postgres::Error` displays as just "db error"; the useful text lives in its `DbError`.
pub fn describe(error: tokio_postgres::Error) -> anyhow::Error {
    match error.as_db_error() {
        Some(db) => {
            let mut text = format!("{}: {}", db.severity(), db.message());
            if let Some(detail) = db.detail() {
                text.push_str(&format!("\nDetail: {detail}"));
            }
            if let Some(hint) = db.hint() {
                text.push_str(&format!("\nHint: {hint}"));
            }
            anyhow::anyhow!(text)
        }
        None => anyhow::Error::new(error),
    }
}

/// Quotes an identifier (schema, table, column) for use in SQL.
///
/// Every generated statement must go through this function. Never splice raw names into SQL.
pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A SQL string literal. Single quotes are doubled, so user text cannot end the literal early.
pub fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// A cell value as SQL: NULL, or a quoted literal that the column type will coerce.
pub fn value_literal(value: &Option<String>) -> String {
    match value {
        Some(text) => literal(text),
        None => "NULL".to_string(),
    }
}

/// An open connection to one database.
pub struct Connection {
    dialect: Dialect,
    client: Client,
    /// Kept to cancel statements over the same kind of connection.
    tls: Option<tls::Connector>,
    /// Set when a statement got no answer in time. The protocol state is unknown after that, so the
    /// connection must be replaced rather than reused.
    broken: std::sync::atomic::AtomicBool,
    /// A server-side cursor is open for "load more"; see [`Connection::open_cursor`].
    cursor: std::sync::atomic::AtomicBool,
    /// Statements run since the log was last read.
    log: std::sync::Mutex<Vec<LogEntry>>,
}

impl Connection {
    /// Opens a connection. Must run inside a Tokio runtime, because the socket is driven by a spawned task.
    pub async fn connect(profile: &Profile) -> Result<Self> {
        let mut config = Config::new();
        config
            .host(&profile.host)
            .port(profile.port)
            .user(&profile.user)
            .dbname(&profile.database)
            .application_name("dibi")
            .connect_timeout(Duration::from_secs(profile.connect_timeout_secs.max(1)));
        if let Some(password) = &profile.password {
            config.password(password);
        }
        if profile.read_only && profile.dialect == Dialect::Postgres {
            config.options("-c default_transaction_read_only=on");
        }
        let context = || format!("connect to {}:{} failed", profile.host, profile.port);

        let (client, tls) = match profile.ssl {
            SslMode::Disable => {
                config.ssl_mode(tokio_postgres::config::SslMode::Disable);
                let (client, connection) = config.connect(NoTls).await.with_context(context)?;
                tokio::spawn(async move {
                    let _ = connection.await;
                });
                (client, None)
            }
            mode => {
                config.ssl_mode(match mode {
                    SslMode::Prefer => tokio_postgres::config::SslMode::Prefer,
                    _ => tokio_postgres::config::SslMode::Require,
                });
                let connector = tls::connector(mode, profile.ca_file.as_deref())?;
                let (client, connection) = config
                    .connect(connector.clone())
                    .await
                    .with_context(context)?;
                tokio::spawn(async move {
                    let _ = connection.await;
                });
                (client, Some(connector))
            }
        };

        let connection = Self {
            dialect: profile.dialect,
            client,
            tls,
            broken: Default::default(),
            cursor: Default::default(),
            log: Default::default(),
        };
        for (i, statement) in profile
            .bootstrap
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.trim().is_empty())
        {
            connection
                .client
                .batch_execute(statement)
                .await
                .map_err(describe)
                .with_context(|| {
                    format!("bootstrap command {} failed: {}", i + 1, statement.trim())
                })?;
        }
        Ok(connection)
    }

    /// The server's version string, for the "Test" button.
    pub async fn server_version(&self) -> Result<String> {
        let sql = match self.dialect {
            Dialect::Postgres => "SELECT version()",
            Dialect::CrateDb => "SELECT version['number'] FROM sys.nodes LIMIT 1",
        };
        let r = self.run(sql, 1).await?;
        Ok(r.rows
            .first()
            .and_then(|r| r[0].clone())
            .unwrap_or_default())
    }

    /// Whether this connection is really encrypted. A connector that is configured is not enough: in `Prefer`
    /// mode a server without TLS is used unencrypted.
    pub fn is_encrypted(&self) -> bool {
        self.tls.as_ref().is_some_and(|c| c.negotiated())
    }

    /// True after a write got no answer within [`WRITE_TIMEOUT`]; drop this connection and reconnect.
    pub fn is_broken(&self) -> bool {
        self.broken.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// True once the connection is gone: the server dropped it, the network failed, or it was closed here.
    /// Every later statement fails; the caller opens a new [`Connection`].
    pub fn is_closed(&self) -> bool {
        self.client.is_closed()
    }

    /// True while a server-side cursor is open, i.e. "Load more" still has something to continue.
    pub fn has_cursor(&self) -> bool {
        self.cursor.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The statements run since the last call, oldest first.
    pub fn take_log(&self) -> Vec<LogEntry> {
        std::mem::take(&mut *self.log.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn record(&self, sql: &str, started: Instant, outcome: &Result<QueryResult>) {
        let mut text = sql.trim().to_string();
        if text.len() > LOG_SQL_CAP {
            text = clip(&text, LOG_SQL_CAP) + " ...";
        }
        let entry = LogEntry {
            at: std::time::SystemTime::now(),
            sql: text,
            elapsed: started.elapsed(),
            // A write reports the rows it touched; a read, the rows it returned.
            rows: outcome
                .as_ref()
                .ok()
                .map(|r| r.rows_affected.map_or(r.rows.len(), |n| n as usize)),
            error: outcome.as_ref().err().map(|e| format!("{e:#}")),
        };
        let mut log = self.log.lock().unwrap_or_else(|e| e.into_inner());
        if log.len() >= LOG_KEEP {
            log.remove(0);
        }
        log.push(entry);
    }

    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    /// Token that cancels the statement currently running on this connection.
    pub fn cancel_token(&self) -> Canceller {
        Canceller {
            token: self.client.cancel_token(),
            tls: self.tls.clone(),
        }
    }

    /// Lists user schemas, excluding PostgreSQL system schemas.
    pub async fn schemas(&self) -> Result<Vec<String>> {
        let sql = match self.dialect {
            Dialect::Postgres => {
                "SELECT nspname FROM pg_namespace \
                 WHERE nspname NOT LIKE 'pg\\_%' AND nspname <> 'information_schema' \
                 ORDER BY nspname"
            }
            Dialect::CrateDb => {
                "SELECT schema_name FROM information_schema.schemata \
                 WHERE schema_name NOT IN ('information_schema', 'pg_catalog', 'sys', 'blob') \
                 ORDER BY schema_name"
            }
        };
        self.single_column(sql).await
    }

    /// Lists tables and views in a schema.
    pub async fn tables(&self, schema: &str) -> Result<Vec<String>> {
        let sql = format!(
            "SELECT table_name FROM information_schema.tables \
             WHERE table_schema = '{}' ORDER BY table_name",
            schema.replace('\'', "''")
        );
        self.single_column(&sql).await
    }

    /// Reads one page by offset. Kept for tables without a primary key and for simple callers; see
    /// [`Connection::read_page`] for keyset paging, which stays fast deep into a big table.
    pub async fn page(
        &self,
        schema: &str,
        table: &str,
        info: &TableInfo,
        offset: u64,
        limit: u64,
    ) -> Result<QueryResult> {
        let request = PageRequest {
            schema,
            table,
            info,
            columns: None,
            position: Position::Offset(offset),
            limit,
            filter: None,
            sort: &[],
        };
        self.read_page(&request).await
    }

    /// Reads one page of a table, server-side.
    ///
    /// Rows come back ordered by the primary key: without an `ORDER BY`, CrateDB (and PostgreSQL after
    /// updates) may return rows in a different order on each call, so pages would overlap or skip rows.
    /// `OFFSET` makes the server walk and discard every skipped row (1.1 s at row 1,000,000 of a CrateDB
    /// table, against 57 ms for the same page by key), so [`Position::After`], [`Position::Before`] and
    /// [`Position::Last`] seek by the key instead.
    ///
    /// On CrateDB the hidden `_seq_no`/`_primary_term` (and `_id` for tables without a primary key) are
    /// read too and returned in [`QueryResult::row_meta`], not as columns.
    pub async fn read_page(&self, request: &PageRequest<'_>) -> Result<QueryResult> {
        let PageRequest {
            schema,
            table,
            info,
            columns,
            position,
            limit,
            filter: user_filter,
            sort,
        } = request;
        let pk = &info.primary_key;
        let keyed = !pk.is_empty();
        let sorted = !sort.is_empty();
        match position {
            Position::Offset(_) | Position::First => {}
            Position::Last => ensure!(
                keyed || sorted,
                "this table has no primary key, so there is no order to read the last page by"
            ),
            Position::After(_) | Position::Before(_) | Position::At(_) => {
                ensure!(
                    keyed,
                    "this table has no primary key, so it can only be paged by offset"
                );
                ensure!(!sorted, "a sorted table is paged by offset");
            }
        }
        for key in sort.iter() {
            ensure!(
                info.column(&key.column).is_some(),
                "cannot sort by unknown column {}",
                key.column
            );
        }

        // Sort keys first, then the primary key so ties keep a stable order.
        let mut order_by: Vec<(&str, bool)> = sort
            .iter()
            .map(|k| (k.column.as_str(), k.descending))
            .collect();
        for c in pk.iter().filter(|c| !sort.iter().any(|k| &k.column == *c)) {
            order_by.push((c.as_str(), false));
        }
        let (keyset, descending, offset) = match position {
            Position::Offset(o) => (None, false, *o),
            Position::First => (None, false, 0),
            Position::Last => (None, true, 0),
            Position::After(key) => (Some(key_after(pk, key, ">")?), false, 0),
            Position::Before(key) => (Some(key_after(pk, key, "<")?), true, 0),
            Position::At(key) => (Some(key_from(pk, key)?), false, 0),
        };
        let mut conditions = Vec::new();
        if let Some(k) = keyset {
            conditions.push(format!("({k})"));
        }
        if let Some(f) = user_filter {
            validate_filter(f)?;
            conditions.push(format!("({f})"));
        }
        let filter = if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        };
        let order = if order_by.is_empty() {
            String::new()
        } else {
            let list = order_by
                .iter()
                .map(|(c, desc)| {
                    format!(
                        "{}{}",
                        quote_ident(c),
                        if *desc != descending { " DESC" } else { "" }
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!(" ORDER BY {list}")
        };

        let hidden: &[&str] = match (self.dialect, info.identity) {
            (Dialect::CrateDb, Identity::RowId) => &["_id", "_seq_no", "_primary_term"],
            (Dialect::CrateDb, Identity::PrimaryKey) => &["_seq_no", "_primary_term"],
            _ => &[],
        };
        // The primary key is always selected, even when the caller hides it: edits and keyset paging need it.
        let select_list = match columns {
            None => "*".to_string(),
            Some(wanted) => {
                let mut names: Vec<&String> = pk.iter().filter(|k| !wanted.contains(k)).collect();
                names.extend(wanted.iter());
                names
                    .iter()
                    .map(|c| quote_ident(c))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        };
        let lead: String = hidden
            .iter()
            .map(|h| format!("{}, ", quote_ident(h)))
            .collect();
        let sql = format!(
            "SELECT {lead}{select_list} FROM {}.{}{filter}{order} LIMIT {limit} OFFSET {offset}",
            quote_ident(schema),
            quote_ident(table)
        );
        // A page is bounded by `limit`, so keeping every row it returns is safe.
        let opts = RunOpts {
            row_cap: *limit as usize,
            cell_cap: CELL_CAP,
            cancel_when_capped: false,
            keeps_cursor: false,
        };
        let mut result = self.run_with(&sql, opts).await?;

        if !hidden.is_empty() {
            let n = hidden.len();
            result.columns.drain(..n);
            let mut meta = Vec::with_capacity(result.rows.len());
            for row in &mut result.rows {
                let lead: Vec<_> = row.drain(..n).collect();
                let mut it = lead.into_iter();
                let row_id = if hidden[0] == "_id" {
                    it.next().flatten()
                } else {
                    None
                };
                meta.push(RowMeta {
                    row_id,
                    seq_no: it.next().flatten(),
                    primary_term: it.next().flatten(),
                });
            }
            result.row_meta = meta;
        }
        // A backwards read came out in reverse key order; the grid shows ascending order.
        if descending {
            result.rows.reverse();
            result.row_meta.reverse();
            // Clipped cell positions refer to row numbers, which just flipped.
            let last = result.rows.len().saturating_sub(1);
            result.clipped = result.clipped.iter().map(|&(r, c)| (last - r, c)).collect();
        }
        Ok(result)
    }

    /// Row count for the table header. Exact and cheap on CrateDB; an estimate from the planner
    /// statistics on PostgreSQL, where `count(*)` scans the whole table. The flag is true when exact.
    pub async fn row_count(
        &self,
        schema: &str,
        table: &str,
        filter: Option<&str>,
    ) -> Result<(u64, bool)> {
        let target = format!("{}.{}", quote_ident(schema), quote_ident(table));
        let parse = |r: QueryResult| -> u64 {
            r.rows
                .first()
                .and_then(|r| r[0].as_deref())
                .and_then(|v| v.parse().ok())
                .unwrap_or(0)
        };
        if let Some(f) = filter {
            validate_filter(f)?;
        }
        match (self.dialect, filter) {
            (Dialect::CrateDb, filter) => {
                let wher = filter.map(|f| format!(" WHERE ({f})")).unwrap_or_default();
                let r = self
                    .run(&format!("SELECT count(*) FROM {target}{wher}"), 1)
                    .await?;
                Ok((parse(r), true))
            }
            (Dialect::Postgres, None) => {
                let sql = format!(
                    "SELECT GREATEST(reltuples, 0)::bigint FROM pg_class WHERE oid = {}::regclass",
                    literal(&target)
                );
                let estimate = parse(self.run(&sql, 1).await?);
                // A table nobody has analysed yet reads as 0 (or -1), which would show "of ~0" above 100 rows.
                // An unknown count is better left unsaid: the header then shows the rows it has.
                ensure!(
                    estimate > 0,
                    "the planner has no row estimate for {target} yet"
                );
                Ok((estimate, false))
            }
            // count(*) over a filtered PostgreSQL table can scan all of it; do not make the user wait for a header.
            (Dialect::Postgres, Some(_)) => bail!("a filtered PostgreSQL table is not counted"),
        }
    }

    /// Everything the grid needs before editing: columns, row identity and the columns the server
    /// will not let an update touch.
    pub async fn table_info(&self, schema: &str, table: &str) -> Result<TableInfo> {
        // CrateDB lists the sub-columns of an object as extra rows named like `obj['a']`; its column names cannot
        // contain brackets, so this keeps only top-level columns. PostgreSQL has no sub-columns and allows `"a[1]"`.
        let top_level = match self.dialect {
            Dialect::CrateDb => " AND column_name NOT LIKE '%[%'",
            Dialect::Postgres => "",
        };
        let sql = format!(
            "SELECT column_name, data_type, is_nullable, is_generated FROM information_schema.columns \
             WHERE table_schema = {} AND table_name = {}{top_level} \
             ORDER BY ordinal_position",
            literal(schema),
            literal(table)
        );
        let columns = self
            .run(&sql, usize::MAX)
            .await?
            .rows
            .into_iter()
            .map(|r| ColumnInfo {
                name: r[0].clone().unwrap_or_default(),
                data_type: r[1].clone().unwrap_or_default(),
                nullable: r[2].as_deref() != Some("NO"),
                generated: r[3].as_deref() == Some("ALWAYS"),
            })
            .collect::<Vec<_>>();
        let primary_key = self.primary_key(schema, table).await?;

        let (mut clustered_by, mut partitioned_by) = (None, Vec::new());
        if self.dialect == Dialect::CrateDb {
            let sql = format!(
                "SELECT clustered_by, partitioned_by FROM information_schema.tables \
                 WHERE table_schema = {} AND table_name = {}",
                literal(schema),
                literal(table)
            );
            if let Some(row) = self.run(&sql, 1).await?.rows.into_iter().next() {
                clustered_by = row[0].clone();
                // Printed as {"a","b"}; names cannot contain quotes or commas, so splitting is safe.
                partitioned_by = row[1]
                    .as_deref()
                    .map(|t| t.trim_matches(|c| c == '{' || c == '}'))
                    .filter(|t| !t.is_empty())
                    .map(|t| {
                        t.split(',')
                            .map(|n| n.trim().trim_matches('"').to_string())
                            .collect()
                    })
                    .unwrap_or_default();
            }
        }
        let identity = if !primary_key.is_empty() {
            Identity::PrimaryKey
        } else if self.dialect == Dialect::CrateDb {
            Identity::RowId
        } else {
            Identity::None
        };
        Ok(TableInfo {
            dialect: Some(self.dialect),
            columns,
            primary_key,
            clustered_by,
            partitioned_by,
            identity,
        })
    }

    /// Column names of the primary key, in key order. Empty when the table has none.
    pub async fn primary_key(&self, schema: &str, table: &str) -> Result<Vec<String>> {
        let sql = format!(
            "SELECT kcu.column_name FROM information_schema.table_constraints tc \
             JOIN information_schema.key_column_usage kcu \
               ON tc.constraint_name = kcu.constraint_name AND tc.table_schema = kcu.table_schema \
               AND tc.table_name = kcu.table_name \
             WHERE tc.constraint_type = 'PRIMARY KEY' AND tc.table_schema = {} AND tc.table_name = {} \
             ORDER BY kcu.ordinal_position",
            literal(schema),
            literal(table)
        );
        self.single_column(&sql).await
    }

    /// Applies staged edits and returns what happened.
    ///
    /// Each statement is sent on its own: CrateDB's wire protocol does not take `BEGIN; ...; COMMIT;`
    /// batches reliably, and a separate message per statement lets us count rows per change.
    /// PostgreSQL runs them in one transaction, so a failure changes nothing. CrateDB has no
    /// transactions, so the changes run in order and a failure reports how many were already applied.
    /// An update or delete that touches no row is an error (the row changed or vanished since it was read).
    pub async fn apply(
        &self,
        schema: &str,
        table: &str,
        info: &TableInfo,
        changes: &[Change],
    ) -> Result<Applied> {
        let statements = changes
            .iter()
            .map(|c| c.to_exec_sql(schema, table, info))
            .collect::<Result<Vec<_>>>()?;
        // Checked before anything runs, so a doomed batch changes nothing on a server without transactions.
        ensure!(
            self.dialect.supports_default_values()
                || !changes
                    .iter()
                    .any(|c| matches!(c, Change::Insert { values } if values.is_empty())),
            "CrateDB cannot insert a row with no values; fill in at least the primary key"
        );
        // An open cursor on PostgreSQL holds a transaction; a batch started inside it would be committed
        // by the cursor's own end.
        self.close_cursor().await;
        let transactional = self.dialect.transactional();
        if transactional {
            self.client.batch_execute("BEGIN").await.map_err(describe)?;
        }
        let mut done = Applied::default();
        for (change, sql) in changes.iter().zip(&statements) {
            let sent = tokio::time::timeout(WRITE_TIMEOUT, self.run(sql, 0)).await;
            let Ok(sent) = sent else {
                // CrateDB sometimes never answers a statement that failed during execution. Waiting
                // forever would freeze the app, so give up; the write may or may not have been applied.
                self.broken
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                let applied = done.statements;
                let total = statements.len();
                bail!(
                    "the server did not answer within {} s, so the connection was closed. \
                     {applied} of {total} changes were confirmed before this one; reload the table to see what was saved",
                    WRITE_TIMEOUT.as_secs()
                );
            };
            let outcome = sent.and_then(|result| {
                let n = result.rows_affected.unwrap_or(0);
                ensure!(n == 1, "{}", change.no_row_message());
                Ok(n)
            });
            match outcome {
                Ok(n) => {
                    done.statements += 1;
                    done.rows_affected += n;
                }
                Err(error) => {
                    if transactional {
                        let _ = self.client.batch_execute("ROLLBACK").await;
                        return Err(error.context("nothing was saved"));
                    }
                    self.refresh(schema, table).await;
                    let (applied, total) = (done.statements, statements.len());
                    return Err(error.context(format!(
                        "{applied} of {total} changes were saved before this one failed"
                    )));
                }
            }
        }
        if transactional {
            self.client
                .batch_execute("COMMIT")
                .await
                .map_err(describe)?;
        } else {
            self.refresh(schema, table).await;
        }
        Ok(done)
    }

    /// Makes recent writes visible to queries. CrateDB refreshes about once a second on its own, so
    /// without this a grid reload right after a save can miss the change. A no-op elsewhere.
    pub async fn refresh(&self, schema: &str, table: &str) {
        if self.dialect == Dialect::CrateDb {
            let sql = format!(
                "REFRESH TABLE {}.{}",
                quote_ident(schema),
                quote_ident(table)
            );
            let _ = self.client.batch_execute(&sql).await;
        }
    }

    /// Runs user-authored SQL exactly as written. Keeps at most `row_cap` rows in memory.
    ///
    /// When the result hits the cap and the statement only reads, the server is told to stop instead of
    /// the rest being downloaded and thrown away: on a table with millions of rows, draining took 39 s
    /// for a 5000-row result (see docs/performance.md). Cells longer than [`CELL_CAP`] are cut.
    pub async fn execute(&self, sql: &str, row_cap: usize) -> Result<QueryResult> {
        let opts = RunOpts {
            row_cap,
            cell_cap: CELL_CAP,
            cancel_when_capped: is_read_only(sql),
            keeps_cursor: false,
        };
        self.run_with(sql, opts).await
    }

    /// Starts a server-side cursor over a read-only statement and returns its first `first` rows.
    ///
    /// This is how a query result is read beyond the first screen: [`Connection::fetch_more`] continues
    /// where this stopped, the server keeps its place, and nothing is downloaded twice or thrown away.
    /// The cursor lives in an open transaction block (a no-op on CrateDB), which [`Connection::close_cursor`] ends;
    /// any other statement on this connection closes the cursor first. Only one cursor exists at a time.
    pub async fn open_cursor(&self, sql: &str, first: usize) -> Result<QueryResult> {
        self.declare_cursor(sql).await?;
        match self.fetch_more(first).await {
            Ok(result) => Ok(result),
            Err(e) => {
                self.close_cursor().await;
                Err(e)
            }
        }
    }

    /// Opens the cursor without reading from it. An error here means the statement could not be started
    /// (a syntax error, an unknown table); an error from [`Connection::fetch_more`] means it failed while running.
    pub async fn declare_cursor(&self, sql: &str) -> Result<()> {
        ensure!(
            is_read_only(sql),
            "only a plain read can be paged with a cursor"
        );
        self.close_cursor().await;
        let sql = sql.trim().trim_end_matches(';').trim();
        // Both servers want a transaction block around DECLARE; CrateDB accepts BEGIN and ignores it.
        self.client.batch_execute("BEGIN").await.map_err(describe)?;
        let declared = self
            .run_cursor(&format!("DECLARE {CURSOR} CURSOR FOR {sql}"), 0)
            .await;
        if let Err(e) = declared {
            self.end_cursor_transaction().await;
            return Err(e);
        }
        self.cursor
            .store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// The next `n` rows of the open cursor; fewer than `n` rows means the result is finished.
    pub async fn fetch_more(&self, n: usize) -> Result<QueryResult> {
        ensure!(
            self.cursor.load(std::sync::atomic::Ordering::Relaxed),
            "no result is open to continue"
        );
        self.run_cursor(&format!("FETCH {n} FROM {CURSOR}"), n)
            .await
    }

    /// Closes the cursor, if one is open. Safe to call at any time.
    pub async fn close_cursor(&self) {
        if self
            .cursor
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            let _ = self.client.batch_execute(&format!("CLOSE {CURSOR}")).await;
            self.end_cursor_transaction().await;
        }
    }

    /// Ends the transaction a PostgreSQL cursor needs. `COMMIT` is accepted by CrateDB as a no-op;
    /// `ROLLBACK` is a syntax error there, so it is never used.
    async fn end_cursor_transaction(&self) {
        let _ = self.client.batch_execute("COMMIT").await;
    }

    async fn run_cursor(&self, sql: &str, row_cap: usize) -> Result<QueryResult> {
        let opts = RunOpts {
            row_cap,
            cell_cap: CELL_CAP,
            cancel_when_capped: false,
            keeps_cursor: true,
        };
        self.run_with(sql, opts).await
    }

    async fn single_column(&self, sql: &str) -> Result<Vec<String>> {
        let result = self.run(sql, usize::MAX).await?;
        Ok(result
            .rows
            .into_iter()
            .filter_map(|row| row.into_iter().next().flatten())
            .collect())
    }

    async fn run(&self, sql: &str, row_cap: usize) -> Result<QueryResult> {
        self.run_with(
            sql,
            RunOpts {
                row_cap,
                ..RunOpts::default()
            },
        )
        .await
    }

    /// Streams a statement and keeps at most `opts.row_cap` rows.
    ///
    /// Past the cap there are two ways to keep the connection usable: drain the remaining rows (slow:
    /// the whole result crosses the network) or cancel the statement on the server (fast, but only
    /// safe for statements that do not write). `opts.cancel_when_capped` chooses the second.
    async fn run_with(&self, sql: &str, opts: RunOpts) -> Result<QueryResult> {
        let started = Instant::now();
        let outcome = self.run_with_inner(sql, opts).await;
        self.record(sql, started, &outcome);
        outcome
    }

    async fn run_with_inner(&self, sql: &str, opts: RunOpts) -> Result<QueryResult> {
        if !opts.keeps_cursor {
            // On PostgreSQL the cursor sits in an open transaction; anything else sent now would run inside it.
            self.close_cursor().await;
        }
        let started = Instant::now();
        if trace() {
            eprintln!(
                "[dibi-db {:?}] >> {}",
                std::thread::current().id(),
                sql.chars().take(160).collect::<String>()
            );
        }
        let stream = self.client.simple_query_raw(sql).await.map_err(describe)?;
        let mut stream = std::pin::pin!(stream);

        let mut result = QueryResult::default();
        let mut cancel_task = None;
        loop {
            let message = match stream.try_next().await {
                Ok(Some(message)) => message,
                Ok(None) => break,
                // The server reports the statement we cancelled ourselves as an error; that is the
                // normal end of a capped result, not a failure.
                Err(e) if cancel_task.is_some() && was_cancelled(&e) => break,
                Err(e) => return Err(describe(e)),
            };
            match message {
                SimpleQueryMessage::RowDescription(columns) => {
                    result.columns = columns.iter().map(|c| c.name().to_string()).collect();
                }
                SimpleQueryMessage::Row(row) => {
                    if result.rows.len() < opts.row_cap {
                        let row_index = result.rows.len();
                        let mut cells = Vec::with_capacity(row.len());
                        for i in 0..row.len() {
                            let cell = row.try_get(i).context("reading row failed")?;
                            cells.push(cell.map(|text| {
                                if text.len() > opts.cell_cap {
                                    result.clipped.insert((row_index, i));
                                    clip(text, opts.cell_cap)
                                } else {
                                    text.to_string()
                                }
                            }));
                        }
                        result.rows.push(cells);
                    } else {
                        result.truncated = true;
                        if opts.cancel_when_capped && cancel_task.is_none() {
                            let canceller = self.cancel_token();
                            cancel_task = Some(tokio::spawn(async move {
                                let outcome = canceller.cancel().await;
                                if trace() {
                                    eprintln!("[dibi-db] cancel after the row cap: {outcome:?}");
                                }
                            }));
                        }
                    }
                }
                SimpleQueryMessage::CommandComplete(count) => {
                    result.rows_affected = Some(count);
                }
                _ => {}
            }
        }
        if let Some(task) = cancel_task {
            // Make sure the cancel request is fully handled before the next statement can start,
            // or it could kill that one instead.
            let _ = task.await;
        }
        result.elapsed = started.elapsed();
        if trace() {
            eprintln!(
                "[dibi-db {:?}] << {} rows in {:?}",
                std::thread::current().id(),
                result.rows.len(),
                result.elapsed
            );
        }
        Ok(result)
    }
}

/// `DIBI_TRACE=1` prints every statement the library sends, for finding a stuck one.
fn trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DIBI_TRACE").is_some())
}

/// Limits for one [`Connection::run_with`].
#[derive(Clone, Copy)]
struct RunOpts {
    row_cap: usize,
    /// Longest cell text kept, in bytes.
    cell_cap: usize,
    cancel_when_capped: bool,
    /// The statement belongs to the open cursor, so it must not close it.
    keeps_cursor: bool,
}

impl Default for RunOpts {
    fn default() -> Self {
        Self {
            row_cap: usize::MAX,
            cell_cap: usize::MAX,
            cancel_when_capped: false,
            keeps_cursor: false,
        }
    }
}

const CURSOR: &str = "dibi_cursor";

/// How long one write statement may go unanswered before the connection is given up on. A single-row
/// write normally takes milliseconds; the limit only exists so a lost answer cannot freeze the app.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(60);

/// Longest cell text kept in memory (bytes). A grid shows the start of a cell; the rest of a 5 MB JSON
/// blob in 5000 rows would be 25 GB.
pub const CELL_CAP: usize = 4096;

/// `text` cut to at most `cap` bytes on a character boundary.
fn clip(text: &str, cap: usize) -> String {
    let mut end = cap.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn was_cancelled(error: &tokio_postgres::Error) -> bool {
    error
        .as_db_error()
        .is_some_and(|db| db.code().code() == "57014" || db.message().contains("Job killed"))
}

/// True when the statement only reads, so stopping it half way cannot leave a partial write.
///
/// Deliberately conservative: a second statement, a data-changing keyword anywhere (a writable CTE, `RETURNING`),
/// or anything that is not a plain read returns false, and the caller falls back to draining.
pub fn is_read_only(sql: &str) -> bool {
    let sql = sql.trim().trim_end_matches(';').trim();
    if sql.contains(';') {
        return false;
    }
    let lower = sql.to_ascii_lowercase();
    let first = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find(|w| !w.is_empty())
        .unwrap_or("");
    if !matches!(first, "select" | "with" | "show" | "values" | "table") {
        return false;
    }
    !lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|w| {
            matches!(
                w,
                "insert"
                    | "update"
                    | "delete"
                    | "returning"
                    | "into"
                    | "merge"
                    | "copy"
                    | "call"
                    | "drop"
                    | "alter"
                    | "create"
            )
        })
}

/// Cancels the statement a connection is running. Cancelling opens a second connection to the server, which must
/// use TLS when the first one did; this keeps what is needed for that.
#[derive(Clone)]
pub struct Canceller {
    token: CancelToken,
    tls: Option<tls::Connector>,
}

impl Canceller {
    pub async fn cancel(&self) -> Result<()> {
        match &self.tls {
            None => self.token.cancel_query(NoTls).await,
            Some(connector) => self.token.cancel_query(connector.clone()).await,
        }
        .context("cancel failed")
    }
}

/// Rejects a profile that cannot be used, before any network call.
pub fn validate(profile: &Profile) -> Result<()> {
    if profile.host.trim().is_empty() {
        bail!("host is empty");
    }
    if profile.user.trim().is_empty() {
        bail!("user is empty");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{clip, is_read_only, key_after, quote_ident};

    #[test]
    fn keyset_filter_for_one_and_many_key_columns() {
        let one = ["id".to_string()];
        assert_eq!(
            key_after(&one, &[Some("5".into())], ">").unwrap(),
            "(\"id\" > '5')"
        );
        let two = ["a".to_string(), "b".to_string()];
        assert_eq!(
            key_after(&two, &[Some("1".into()), Some("o'x".into())], "<").unwrap(),
            "(\"a\" < '1') OR (\"a\" = '1' AND \"b\" < 'o''x')"
        );
        assert!(key_after(&two, &[Some("1".into())], ">").is_err());
        assert!(key_after(&one, &[None], ">").is_err());
    }

    #[test]
    fn only_plain_reads_may_be_cancelled_early() {
        for ok in [
            "SELECT * FROM t",
            "  select 1;",
            "WITH a AS (SELECT 1) SELECT * FROM a",
            "show tables",
            "TABLE t",
        ] {
            assert!(is_read_only(ok), "{ok}");
        }
        for no in [
            "DELETE FROM t RETURNING *",
            "UPDATE t SET a = 1",
            "INSERT INTO t VALUES (1)",
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            "SELECT 1; DELETE FROM t",
            "SELECT * INTO copy_t FROM t",
            "COPY t TO '/x'",
            "",
            "-- comment\nSELECT 1",
        ] {
            assert!(!is_read_only(no), "{no}");
        }
    }

    #[test]
    fn clip_never_splits_a_character() {
        assert_eq!(clip("héllo", 2), "h"); // 'é' is two bytes at 1..3
        assert_eq!(clip("héllo", 3), "hé");
        assert_eq!(clip("abc", 10), "abc");
    }

    #[test]
    fn quotes_plain_names() {
        assert_eq!(quote_ident("users"), "\"users\"");
    }

    #[test]
    fn escapes_embedded_quotes() {
        assert_eq!(quote_ident("we\"ird"), "\"we\"\"ird\"");
    }

    #[test]
    fn keeps_spaces_and_dots_inside_quotes() {
        assert_eq!(quote_ident("my table.v2"), "\"my table.v2\"");
    }
}

#[cfg(test)]
mod literal_tests {
    use super::*;

    #[test]
    fn quotes_are_doubled_so_text_cannot_end_the_literal() {
        assert_eq!(literal("o'brien"), "'o''brien'");
        assert_eq!(literal("x'; DROP TABLE t; --"), "'x''; DROP TABLE t; --'");
    }

    #[test]
    fn none_is_sql_null() {
        assert_eq!(value_literal(&None), "NULL");
        assert_eq!(value_literal(&Some("a".into())), "'a'");
    }
}
