//! Background database worker. The UI thread never blocks on the network: it sends a [`Cmd`] and
//! polls [`Event`]s each frame.

use std::collections::HashMap;
use std::sync::{Arc, mpsc};

use dibi_db::{
    Applied, Canceller, Change, Connection, Identity, LogEntry, Object, PageRequest, Position,
    Profile, QueryResult, SortKey, TableInfo,
};

use crate::config::Ssh;
use crate::tunnel::{self, Tunnel};
use tokio::runtime::{Builder, Handle};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

/// Rows kept from a query that cannot be paged with a cursor (see `State::execute`).
pub const ROW_CAP: usize = 5_000;
/// The most rows a page the pager jumps to (First, Next, ...) holds; wide tables get fewer, see `load_rows`.
pub const PAGE_SIZE: u64 = 200;
/// Cells asked for by a page the pager jumps to: keeps the first paint of a 900-column table as quick as a narrow one.
const PAGE_CELLS: usize = 100_000;
/// Rows in the first screenful of a query result: small, so it arrives at once.
const FIRST_FETCH: usize = 500;
/// Cells (rows x columns) asked for by one "Load more": bounds a batch of a 900-column result as well as a 3-column one.
const FETCH_CELLS: usize = 400_000;
/// Cells held for one query result. Measured, not estimated: 1,500,000 cells (125,000 rows x 12 columns)
/// took the process from 113 MiB to 211 MiB, about 65 bytes a cell (a heap string plus its header), which broke the
/// 150 MiB budget. 450,000 cells (37,500 rows x 12 columns) keeps the worst case under the budget. The real fix is to store a result as one
/// buffer plus offsets instead of a `String` per cell (docs/TODO.md).
pub const MAX_RESULT_CELLS: usize = 450_000;

/// Rows of a page the pager jumps to when the setting is automatic: 200, fewer when the table is wide.
fn auto_page_rows(columns: usize) -> u64 {
    (PAGE_CELLS / columns.max(1)).clamp(50, PAGE_SIZE as usize) as u64
}

/// Rows of one scroll-driven batch when the setting is automatic: as many as `FETCH_CELLS` allows, so a
/// narrow table streams in thousands of rows at a time and a wide one in a few hundred.
fn auto_append_rows(columns: usize) -> u64 {
    (FETCH_CELLS / columns.max(1)).clamp(PAGE_SIZE as usize, 2_000) as u64
}

/// Rows to read in one load of a table `columns` wide. `setting` is the user's rows-per-load (`None` is
/// automatic); either way one read never holds more than `MAX_RESULT_CELLS`.
pub fn load_rows(setting: Option<u64>, columns: usize, append: bool) -> u64 {
    let columns = columns.max(1);
    let wanted = setting.unwrap_or(if append {
        auto_append_rows(columns)
    } else {
        auto_page_rows(columns)
    });
    wanted.clamp(1, (MAX_RESULT_CELLS / columns).max(1) as u64)
}

/// Rows the next scroll-driven batch may hold when `loaded` rows are already there: the batch size
/// (`load_rows`) cut down to what still fits under `MAX_RESULT_CELLS`. Zero means the result is full and
/// the pager's Next has to move the window instead.
pub fn append_rows(setting: Option<u64>, columns: usize, loaded: usize) -> u64 {
    let columns = columns.max(1);
    let room = MAX_RESULT_CELLS.saturating_sub(loaded * columns) / columns;
    load_rows(setting, columns, true).min(room as u64)
}

pub enum Cmd {
    /// Opens a connection, through an SSH tunnel first when `ssh` is set.
    Connect {
        profile: Profile,
        ssh: Option<Ssh>,
    },
    /// Connects, reads the server version, and closes again: the "Test" button.
    Test {
        profile: Profile,
        ssh: Option<Ssh>,
    },
    Disconnect,
    /// Reads the explorer's first level again (schemas and databases): something was created since.
    Refresh,
    /// The objects of one kind in one container, as the driver's explorer describes them.
    Objects {
        container: String,
        kind: String,
    },
    /// The statement that defines an object.
    Definition {
        object: Object,
        purpose: Purpose,
    },
    /// One page of a table. `base` is the absolute row number the UI believes the neighbouring page
    /// ended or started at, so keyset moves can keep a running row number without counting.
    Page {
        /// The tab that asked; the answer carries it back.
        tab: u64,
        schema: String,
        table: String,
        position: Position,
        /// `None` reads every column.
        columns: Option<Vec<String>>,
        /// A `WHERE` condition typed by the user.
        filter: Option<String>,
        /// False for a view or foreign table: its rows are shown but never edited.
        writable: bool,
        sort: Vec<SortKey>,
        base: u64,
        /// Add the rows to the result already shown (answered with `Event::Appended`) instead of
        /// replacing it: the grid asks for this when the user scrolls to the end.
        append: bool,
        /// Rows to read; `None` lets `load_rows` pick for the width of the table.
        limit: Option<u64>,
    },
    Execute {
        tab: u64,
        sql: String,
    },
    /// The next batch of the query result that is open, if it is this tab's.
    More {
        tab: u64,
        /// Rows wanted; `None` sizes the batch by the width of the result.
        rows: Option<u64>,
    },
    /// Saves staged edits to one table.
    Apply {
        tab: u64,
        schema: String,
        table: String,
        info: Arc<TableInfo>,
        changes: Vec<Change>,
    },
}

/// What a definition is wanted for: a new query tab to edit and run, or the console's Structure view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    NewTab,
    Structure,
}

pub enum Event {
    Connected {
        /// The first level of the explorer (schemas).
        containers: Vec<String>,
        /// Databases on the server that can be switched to; empty when there is only one.
        databases: Vec<String>,
        cancel: Canceller,
        info: ConnectionInfo,
    },
    /// The answer to `Refresh`.
    Containers {
        containers: Vec<String>,
        databases: Vec<String>,
    },
    /// The Test button worked.
    Tested(String),
    Disconnected,
    Objects {
        container: String,
        kind: String,
        items: Vec<Object>,
    },
    Definition {
        object: Object,
        purpose: Purpose,
        text: Result<String, String>,
    },
    /// `page` is set when the result is a table page, so the UI can drive the pager and edits.
    /// `more` is set when the server has more rows for this query.
    Result {
        tab: u64,
        result: QueryResult,
        page: Option<PageInfo>,
        more: bool,
    },
    /// More rows for the result already shown. `ceiling` means loading stopped at the memory limit.
    Appended {
        tab: u64,
        result: QueryResult,
        more: bool,
        ceiling: bool,
    },
    /// Edits were saved; the UI reloads the page next.
    Saved {
        tab: u64,
        applied: Applied,
    },
    /// A command of one tab failed; the message belongs under that tab, not only in the status line.
    Failed {
        tab: u64,
        message: String,
    },
    /// Statements the connection ran since the last event, for the console's Log.
    Log(Vec<LogEntry>),
    /// The connection is gone (the server dropped it, the network failed, a write got no answer). Unlike
    /// `Disconnected`, nothing is closed on the UI side: tabs and staged edits stay, and the user reconnects.
    Lost(String),
    Error(String),
}

/// Everything `State::page` needs; a struct because a page has many knobs.
struct PageArgs {
    tab: u64,
    schema: String,
    table: String,
    position: Position,
    columns: Option<Vec<String>>,
    filter: Option<String>,
    writable: bool,
    sort: Vec<SortKey>,
    base: u64,
    append: bool,
    limit: Option<u64>,
}

/// What the app shows about the open connection.
#[derive(Clone, Debug, Default)]
pub struct ConnectionInfo {
    pub version: String,
    pub encrypted: bool,
    pub tunnel: bool,
}

#[derive(Clone, Debug)]
pub struct PageInfo {
    pub schema: String,
    pub table: String,
    /// Row number of the first row shown (0-based), when it is known.
    pub offset: Option<u64>,
    /// Rows in the table (or matching the filter), and whether the number is exact.
    pub total: Option<(u64, bool)>,
    pub at_start: bool,
    pub at_end: bool,
    /// The columns being read; `None` is all of them.
    pub columns: Option<Vec<String>>,
    pub filter: Option<String>,
    pub sort: Vec<SortKey>,
    /// False for a view or foreign table.
    pub writable: bool,
    /// Columns, row identity and immutable columns. Identity `None` means the table is read-only.
    pub info: Arc<TableInfo>,
}

pub struct Worker {
    handle: Handle,
    tx: UnboundedSender<Cmd>,
    pub events: mpsc::Receiver<Event>,
}

/// The open query result: what "Load more" needs to size the next batch and to stop at the ceiling.
struct Stream {
    /// The tab whose result the server-side cursor belongs to.
    tab: u64,
    columns: usize,
    cells: usize,
}

#[derive(Default)]
struct State {
    conn: Option<Connection>,
    /// The SSH tunnel the connection runs through; dropping it ends the ssh process.
    tunnel: Option<Tunnel>,
    /// Table metadata is read when a table is opened (from the start) and reused while paging.
    infos: HashMap<(String, String), Arc<TableInfo>>,
    counts: HashMap<(String, String), (u64, bool)>,
    stream: Option<Stream>,
}

impl State {
    fn reset(&mut self) {
        self.conn = None;
        self.tunnel = None;
        self.infos.clear();
        self.counts.clear();
        self.stream = None;
    }

    /// Hands the statements the connection ran since the last call to the UI.
    fn flush_log(&self, send: &impl Fn(Event)) {
        if let Some(c) = &self.conn {
            let log = c.take_log();
            if !log.is_empty() {
                send(Event::Log(log));
            }
        }
    }

    /// Runs one command, then reports the statements it sent to the server.
    async fn run(&mut self, cmd: Cmd, send: &impl Fn(Event)) {
        self.handle(cmd, send).await;
        self.flush_log(send);
        // A dead connection answers every later command with an error; say so once, and drop it.
        let message = self.conn.as_ref().and_then(|c| {
            if c.is_broken() {
                // A write got no answer: the connection's state is unknown, so it is not reused.
                Some("a write got no answer from the server and the connection was dropped")
            } else if c.is_closed() {
                Some("the server closed the connection")
            } else {
                None
            }
        });
        if let Some(message) = message {
            self.reset();
            send(Event::Lost(message.into()));
        }
    }

    async fn handle(&mut self, cmd: Cmd, send: &impl Fn(Event)) {
        match cmd {
            Cmd::Connect { profile, ssh } => {
                self.reset();
                match open_connection(profile, ssh).await {
                    Ok((c, tunnel, info)) => {
                        let containers = match c.containers().await {
                            Ok(containers) => containers,
                            Err(e) => return send(Event::Error(format!("{e:#}"))),
                        };
                        // Not every server has more than one database, and listing them must not block connecting.
                        let databases = c.databases().await.unwrap_or_default();
                        let cancel = c.cancel_token();
                        self.conn = Some(c);
                        self.tunnel = tunnel;
                        send(Event::Connected {
                            containers,
                            databases,
                            cancel,
                            info,
                        });
                    }
                    Err(e) => send(Event::Error(e)),
                }
            }
            Cmd::Test { profile, ssh } => {
                // A test never replaces the connection that is open; it uses its own and closes it.
                match open_connection(profile, ssh).await {
                    Ok((c, _tunnel, info)) => {
                        let secure = if info.encrypted {
                            "encrypted"
                        } else {
                            "not encrypted"
                        };
                        let via = if info.tunnel { ", through SSH" } else { "" };
                        send(Event::Tested(format!(
                            "Connected: {} ({secure}{via})",
                            info.version
                        )));
                        drop(c);
                    }
                    Err(e) => send(Event::Error(e)),
                }
            }
            Cmd::Disconnect => {
                self.reset();
                send(Event::Disconnected);
            }
            other => {
                if self.conn.is_none() && !matches!(other, Cmd::Test { .. }) {
                    send(Event::Error("not connected".into()));
                    return;
                }
                self.with_connection(other, send).await;
            }
        }
    }

    async fn with_connection(&mut self, cmd: Cmd, send: &impl Fn(Event)) {
        match cmd {
            Cmd::Refresh => {
                let c = self.conn.as_ref().expect("checked");
                match c.containers().await {
                    Ok(containers) => {
                        let databases = c.databases().await.unwrap_or_default();
                        send(Event::Containers {
                            containers,
                            databases,
                        });
                    }
                    Err(e) => send(Event::Error(format!("{e:#}"))),
                }
            }
            Cmd::Objects { container, kind } => {
                let c = self.conn.as_ref().expect("checked");
                match c.objects(&container, &kind).await {
                    Ok(items) => send(Event::Objects {
                        container,
                        kind,
                        items,
                    }),
                    Err(e) => send(Event::Error(format!("{e:#}"))),
                }
            }
            Cmd::Definition { object, purpose } => {
                let c = self.conn.as_ref().expect("checked");
                let text = c.definition(&object).await.map_err(|e| format!("{e:#}"));
                send(Event::Definition {
                    object,
                    purpose,
                    text,
                });
            }
            Cmd::Page {
                tab,
                schema,
                table,
                position,
                columns,
                filter,
                writable,
                sort,
                base,
                append,
                limit,
            } => {
                self.stream = None;
                self.page(
                    PageArgs {
                        tab,
                        schema,
                        table,
                        position,
                        columns,
                        filter,
                        writable,
                        sort,
                        base,
                        append,
                        limit,
                    },
                    send,
                )
                .await;
            }
            Cmd::Execute { tab, sql } => self.execute(tab, sql, send).await,
            Cmd::More { tab, rows } => self.more(tab, rows, send).await,
            Cmd::Apply {
                tab,
                schema,
                table,
                info,
                changes,
            } => {
                self.stream = None;
                let c = self.conn.as_ref().expect("checked");
                match c.apply(&schema, &table, &info, &changes).await {
                    Ok(applied) => send(Event::Saved { tab, applied }),
                    // A broken connection is dropped by `run` once this failure has been reported.
                    Err(e) => send(Event::Failed {
                        tab,
                        message: format!("{e:#}"),
                    }),
                }
            }
            Cmd::Connect { .. } | Cmd::Test { .. } | Cmd::Disconnect => {
                unreachable!("handled in `handle`")
            }
        }
    }

    async fn page(&mut self, args: PageArgs, send: &impl Fn(Event)) {
        let PageArgs {
            tab,
            schema,
            table,
            position,
            columns,
            filter,
            writable,
            sort,
            base,
            append,
            limit: requested,
        } = args;
        let c = self.conn.as_ref().expect("checked");
        let id = (schema.clone(), table.clone());
        // Opening a table (from the start) refreshes what is known about it; paging reuses it.
        let opening = matches!(position, Position::First | Position::Offset(0));
        if opening || !self.infos.contains_key(&id) {
            match c.table_info(&schema, &table).await {
                Ok(mut info) => {
                    if !writable {
                        // A view has no `_id` to name a row by and nothing to write to.
                        info.identity = Identity::None;
                    }
                    self.infos.insert(id.clone(), Arc::new(info));
                }
                Err(e) => {
                    return send(Event::Failed {
                        tab,
                        message: format!("{e:#}"),
                    });
                }
            }
            // The count follows the filter, so it is read again whenever the page restarts.
            match c.row_count(&schema, &table, filter.as_deref()).await {
                Ok(n) => {
                    self.counts.insert(id.clone(), n);
                }
                Err(_) => {
                    self.counts.remove(&id);
                }
            }
        }
        let info = self.infos[&id].clone();
        let total = self.counts.get(&id).copied();
        let width = columns.as_ref().map_or(info.columns.len(), Vec::len);
        let limit = load_rows(requested, width, append);
        let request = PageRequest {
            schema: &schema,
            table: &table,
            info: &info,
            columns: columns.as_deref(),
            position: position.clone(),
            limit,
            filter: filter.as_deref(),
            sort: &sort,
        };
        match c.read_page(&request).await {
            Ok(result) => {
                let n = result.rows.len() as u64;
                if append {
                    return send(Event::Appended {
                        tab,
                        result,
                        more: n >= limit,
                        ceiling: false,
                    });
                }
                let (offset, at_start, at_end) = match &position {
                    Position::Offset(o) => (Some(*o), *o == 0, n < limit),
                    Position::First => (Some(0), true, n < limit),
                    Position::Last => (total.map(|(t, _)| t.saturating_sub(n)), false, true),
                    Position::After(_) => (Some(base), false, n < limit),
                    Position::At(_) => (Some(base), base == 0, n < limit),
                    Position::Before(_) => (Some(base.saturating_sub(n)), n < limit, false),
                };
                send(Event::Result {
                    tab,
                    result,
                    page: Some(PageInfo {
                        schema,
                        table,
                        offset,
                        total,
                        at_start,
                        at_end,
                        columns,
                        filter,
                        sort,
                        writable,
                        info,
                    }),
                    more: false,
                });
            }
            Err(e) => send(Event::Failed {
                tab,
                message: format!("{e:#}"),
            }),
        }
    }

    /// Runs the user's SQL. A plain read goes through a server-side cursor, so the first rows arrive at
    /// once and "Load more" continues from there; anything else runs normally with a row cap.
    async fn execute(&mut self, tab: u64, sql: String, send: &impl Fn(Event)) {
        let c = self.conn.as_ref().expect("checked");
        self.stream = None;
        if dibi_db::is_read_only(&sql) {
            // If the cursor cannot be declared (SHOW, a syntax error, ...), fall through and run the
            // statement normally, which also gives the authoritative error.
            if c.declare_cursor(&sql).await.is_ok() {
                match c.fetch_more(FIRST_FETCH).await {
                    Ok(result) => {
                        let columns = result.columns.len().max(1);
                        let more = result.rows.len() == FIRST_FETCH;
                        self.stream = Some(Stream {
                            tab,
                            columns,
                            cells: result.rows.len() * columns,
                        });
                        return send(Event::Result {
                            tab,
                            result,
                            page: None,
                            more,
                        });
                    }
                    // It started but failed while running: report that, do not run it a second time.
                    Err(e) => {
                        c.close_cursor().await;
                        return send(Event::Failed {
                            tab,
                            message: format!("{e:#}"),
                        });
                    }
                }
            }
        }
        match c.execute(&sql, ROW_CAP).await {
            Ok(result) => send(Event::Result {
                tab,
                result,
                page: None,
                more: false,
            }),
            Err(e) => send(Event::Failed {
                tab,
                message: format!("{e:#}"),
            }),
        }
    }

    async fn more(&mut self, tab: u64, rows: Option<u64>, send: &impl Fn(Event)) {
        let c = self.conn.as_ref().expect("checked");
        // The server holds one cursor. Any other statement closes it, and so does a query in another tab.
        let stream = match self.stream.as_mut() {
            Some(s) if s.tab == tab && c.has_cursor() => s,
            _ => {
                return send(Event::Failed {
                    tab,
                    message: "the rest of this result is gone: another statement closed it on the server. Run the query again to load more".into(),
                });
            }
        };
        let room = MAX_RESULT_CELLS.saturating_sub(stream.cells) / stream.columns;
        let auto = (FETCH_CELLS / stream.columns).clamp(100, 5_000);
        let batch = rows.map_or(auto, |r| r as usize).min(room);
        if batch == 0 {
            return send(Event::Appended {
                tab,
                result: QueryResult::default(),
                more: false,
                ceiling: true,
            });
        }
        match c.fetch_more(batch).await {
            Ok(result) => {
                stream.cells += result.rows.len() * stream.columns;
                let more = result.rows.len() == batch;
                let ceiling = more && stream.cells + stream.columns > MAX_RESULT_CELLS;
                send(Event::Appended {
                    tab,
                    result,
                    more: more && !ceiling,
                    ceiling,
                });
            }
            Err(e) => send(Event::Failed {
                tab,
                message: format!("{e:#}"),
            }),
        }
    }
}

/// Opens the tunnel (if asked), connects, and reads what the status line needs.
async fn open_connection(
    mut profile: Profile,
    ssh: Option<Ssh>,
) -> Result<(Connection, Option<Tunnel>, ConnectionInfo), String> {
    let mut tunnel = None;
    if let Some(ssh) = ssh {
        let (host, port) = (profile.host.clone(), profile.port);
        let wait = std::time::Duration::from_secs(profile.connect_timeout_secs.max(5));
        // ssh is started and polled with blocking calls, so it runs off the database thread.
        let opened = tokio::task::spawn_blocking(move || tunnel::open(&ssh, &host, port, wait))
            .await
            .map_err(|e| e.to_string())??;
        profile.host = "127.0.0.1".into();
        profile.port = opened.local_port;
        tunnel = Some(opened);
    }
    dibi_db::validate(&profile).map_err(|e| format!("{e:#}"))?;
    let connection = Connection::connect(&profile)
        .await
        .map_err(|e| format!("{e:#}"))?;
    let version = connection.server_version().await.unwrap_or_default();
    let info = ConnectionInfo {
        version,
        encrypted: connection.is_encrypted(),
        tunnel: tunnel.is_some(),
    };
    Ok((connection, tunnel, info))
}

impl Worker {
    pub fn start(repaint: impl Fn() + Send + Sync + 'static) -> Self {
        // One worker thread is enough: statements run one at a time and the work is I/O bound.
        let runtime = Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let handle = runtime.handle().clone();
        let (tx, mut rx) = unbounded_channel::<Cmd>();
        let (etx, events) = mpsc::channel::<Event>();

        // The runtime lives on its own thread: `block_on` drives the command loop, and `Handle::spawn`
        // (used for cancel) runs beside it on that same thread.
        std::thread::Builder::new()
            .name("dibi-db".into())
            .spawn(move || {
                runtime.block_on(async move {
                    let mut state = State::default();
                    let send = |event: Event| {
                        let _ = etx.send(event);
                        repaint();
                    };
                    while let Some(cmd) = rx.recv().await {
                        state.run(cmd, &send).await;
                    }
                });
            })
            .expect("spawn db thread");

        Self { handle, tx, events }
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }

    /// Cancels the running statement. Runs beside the worker loop, which is busy with that statement.
    pub fn cancel(&self, canceller: Canceller) {
        self.handle.spawn(async move {
            let _ = canceller.cancel().await;
        });
    }
}

/// The command/event protocol against live servers: what the UI relies on when it sends a tab's command and waits
/// for the answer. Skipped without the servers (see `crates/dibi-db/tests`) unless `DIBI_REQUIRE_DB=1`.
#[cfg(test)]
mod tests {
    use super::{MAX_RESULT_CELLS, append_rows, load_rows};

    #[test]
    fn automatic_sizes_follow_the_width_of_the_table() {
        // A page the pager jumps to: 200 rows, fewer when wide, never fewer than 50.
        assert_eq!(load_rows(None, 3, false), 200);
        assert_eq!(load_rows(None, 900, false), 111);
        assert_eq!(load_rows(None, 5_000, false), 50);
        // A scroll-driven batch is much bigger: a narrow table streams, a wide one gets hundreds.
        assert_eq!(load_rows(None, 3, true), 2_000);
        assert_eq!(load_rows(None, 900, true), 444);
    }

    #[test]
    fn a_chosen_size_is_kept_but_cannot_break_the_memory_ceiling() {
        assert_eq!(load_rows(Some(1_000), 12, false), 1_000);
        assert_eq!(load_rows(Some(1_000), 12, true), 1_000);
        // 10,000 rows of 100 columns would be a million cells; the ceiling allows 4,500 rows.
        assert_eq!(
            load_rows(Some(10_000), 100, true),
            (MAX_RESULT_CELLS / 100) as u64
        );
        assert_eq!(load_rows(Some(0), 12, true), 1);
    }

    #[test]
    fn a_batch_shrinks_to_what_still_fits_and_then_stops() {
        // 300 columns: the old rule refused to load anything at all (200 + 1,333 rows is over the ceiling).
        assert!(append_rows(None, 300, 200) > 0);
        // Half full: the batch is cut to the room left.
        let columns = 10;
        let loaded = MAX_RESULT_CELLS / columns - 500;
        assert_eq!(append_rows(None, columns, loaded), 500);
        // Full: nothing, so the app leaves the rest to the pager's Next.
        assert_eq!(append_rows(None, columns, MAX_RESULT_CELLS / columns), 0);
    }

    use std::time::Duration;

    use dibi_db::{Dialect, Profile};

    use super::*;

    fn postgres() -> Profile {
        Profile {
            name: "worker-postgres".into(),
            dialect: Dialect::Postgres,
            host: "localhost".into(),
            port: 5434,
            user: "postgres".into(),
            password: Some("dibi".into()),
            database: "dibi".into(),
            ..Default::default()
        }
    }

    fn cratedb() -> Profile {
        Profile {
            name: "worker-cratedb".into(),
            dialect: Dialect::CrateDb,
            host: "localhost".into(),
            port: 5433,
            user: "crate".into(),
            password: None,
            database: "crate".into(),
            ..Default::default()
        }
    }

    /// A worker and what it has said: the next event that is not log output, and the log kept on the side.
    struct Probe {
        worker: Worker,
        log: Vec<LogEntry>,
    }

    impl Probe {
        fn new() -> Self {
            Self {
                worker: Worker::start(|| {}),
                log: Vec::new(),
            }
        }

        fn send(&self, cmd: Cmd) {
            self.worker.send(cmd);
        }

        /// The next event that is not a log batch.
        fn next(&mut self) -> Event {
            loop {
                match self.worker.events.recv_timeout(Duration::from_secs(60)) {
                    Ok(Event::Log(entries)) => self.log.extend(entries),
                    Ok(event) => return event,
                    Err(e) => panic!("the worker said nothing for 60 s: {e}"),
                }
            }
        }

        /// Runs `sql` in `tab` and expects a result.
        fn run(&mut self, tab: u64, sql: &str) -> QueryResult {
            self.send(Cmd::Execute {
                tab,
                sql: sql.into(),
            });
            match self.next() {
                Event::Result { tab: t, result, .. } if t == tab => result,
                other => panic!(
                    "{sql}: expected a result for tab {tab}, got {}",
                    name(&other)
                ),
            }
        }
    }

    fn name(event: &Event) -> String {
        match event {
            Event::Connected { .. } => "Connected".into(),
            Event::Tested(_) => "Tested".into(),
            Event::Containers { .. } => "Containers".into(),
            Event::Disconnected => "Disconnected".into(),
            Event::Objects { .. } => "Objects".into(),
            Event::Definition { purpose, .. } => format!("Definition({purpose:?})"),
            Event::Result { tab, .. } => format!("Result(tab {tab})"),
            Event::Appended { tab, .. } => format!("Appended(tab {tab})"),
            Event::Saved { tab, .. } => format!("Saved(tab {tab})"),
            Event::Failed { tab, message } => format!("Failed(tab {tab}): {message}"),
            Event::Log(_) => "Log".into(),
            Event::Lost(m) => format!("Lost: {m}"),
            Event::Error(m) => format!("Error: {m}"),
        }
    }

    /// Connects, or says the server is missing (and fails when the run insists on servers).
    fn connect(probe: &mut Probe, profile: Profile) -> Option<(Vec<String>, ConnectionInfo)> {
        probe.send(Cmd::Connect {
            profile: profile.clone(),
            ssh: None,
        });
        match probe.next() {
            Event::Connected {
                containers, info, ..
            } => Some((containers, info)),
            Event::Error(message) => {
                assert!(
                    std::env::var_os("DIBI_REQUIRE_DB").is_none(),
                    "{} is required but unreachable: {message}",
                    profile.name
                );
                eprintln!("skipping {}: {message}", profile.name);
                None
            }
            other => panic!("expected Connected, got {}", name(&other)),
        }
    }

    fn page(tab: u64, schema: &str, table: &str, position: Position, base: u64) -> Cmd {
        Cmd::Page {
            tab,
            schema: schema.into(),
            table: table.into(),
            position,
            columns: None,
            filter: None,
            writable: true,
            sort: Vec::new(),
            base,
            append: false,
            limit: None,
        }
    }

    /// The same read, but added to the result already shown.
    fn page_more(tab: u64, schema: &str, table: &str, position: Position) -> Cmd {
        match page(tab, schema, table, position, 0) {
            Cmd::Page {
                tab,
                schema,
                table,
                position,
                columns,
                filter,
                writable,
                sort,
                base,
                ..
            } => Cmd::Page {
                tab,
                schema,
                table,
                position,
                columns,
                filter,
                writable,
                sort,
                base,
                append: true,
                limit: None,
            },
            _ => unreachable!(),
        }
    }

    fn cell(column: &str, value: &str) -> (String, Option<String>) {
        (column.into(), Some(value.into()))
    }

    /// Everything a user does in a session, in the order they do it, with two tabs interleaved.
    fn session(profile: Profile, schema: &str, table: &str) {
        let mut p = Probe::new();
        let Some((containers, info)) = connect(&mut p, profile.clone()) else {
            return;
        };
        assert!(containers.iter().any(|c| c == schema), "{containers:?}");
        assert!(!info.version.is_empty(), "the status line needs a version");
        let dialect = profile.dialect;
        let q = format!("\"{schema}\".\"{table}\"");

        // Tab 7 builds the table and fills it with enough rows for two pages and a "load more".
        p.run(7, &format!("DROP TABLE IF EXISTS {q}"));
        p.run(7, &format!("CREATE TABLE {q} (id INT PRIMARY KEY, v TEXT)"));
        p.run(
            7,
            &format!("INSERT INTO {q} SELECT g, 'row ' || g FROM generate_series(1, 1200) g"),
        );
        if dialect == Dialect::CrateDb {
            p.run(7, &format!("REFRESH TABLE {q}"));
        }

        // The explorer's folder lists it.
        p.send(Cmd::Objects {
            container: schema.into(),
            kind: "tables".into(),
        });
        let object = match p.next() {
            Event::Objects { items, .. } => items
                .into_iter()
                .find(|o| o.name == table)
                .unwrap_or_else(|| panic!("{table} is not in the folder")),
            other => panic!("expected Objects, got {}", name(&other)),
        };

        // Tab 3 opens the table: first page, then the next one by key.
        p.send(page(3, schema, table, Position::First, 0));
        let (first, table_info) = match p.next() {
            Event::Result {
                tab: 3,
                result,
                page: Some(info),
                more: false,
            } => {
                assert_eq!(info.offset, Some(0));
                assert!(info.at_start && !info.at_end);
                assert_eq!(info.info.primary_key, ["id"]);
                (result, info.info.clone())
            }
            other => panic!("expected the first page for tab 3, got {}", name(&other)),
        };
        assert_eq!(first.rows.len(), PAGE_SIZE as usize);
        assert_eq!(first.rows[0][0].as_deref(), Some("1"));
        let last_key = first.rows.last().unwrap()[0].clone();
        p.send(page(3, schema, table, Position::After(vec![last_key]), 200));
        match p.next() {
            Event::Result {
                tab: 3,
                result,
                page: Some(info),
                ..
            } => {
                assert_eq!(result.rows[0][0].as_deref(), Some("201"));
                assert_eq!(info.offset, Some(200));
            }
            other => panic!("expected the second page, got {}", name(&other)),
        }

        // Scrolling to the end asks for the rest as one batch added to the result, not a replacement.
        p.send(page_more(
            3,
            schema,
            table,
            Position::After(vec![Some("200".into())]),
        ));
        match p.next() {
            Event::Appended {
                tab: 3,
                result,
                more,
                ceiling,
            } => {
                assert_eq!(result.rows.len(), 1000, "rows 201..=1200 in one batch");
                assert_eq!(result.rows[0][0].as_deref(), Some("201"));
                assert!(!more && !ceiling, "the table is exhausted");
            }
            other => panic!("expected Appended for tab 3, got {}", name(&other)),
        }

        // Tab 5 runs a query with more rows than one batch; the cursor belongs to it.
        p.send(Cmd::Execute {
            tab: 5,
            sql: format!("SELECT id FROM {q} ORDER BY id"),
        });
        match p.next() {
            Event::Result {
                tab: 5,
                result,
                page: None,
                more: true,
            } => assert_eq!(result.rows.len(), FIRST_FETCH),
            other => panic!("expected a streamed result for tab 5, got {}", name(&other)),
        }
        // Another tab cannot continue it...
        p.send(Cmd::More { tab: 6, rows: None });
        match p.next() {
            Event::Failed { tab: 6, message } => {
                assert!(message.contains("gone"), "{message}");
            }
            other => panic!("tab 6 has no result to continue, got {}", name(&other)),
        }
        // ...the owner can.
        p.send(Cmd::More { tab: 5, rows: None });
        match p.next() {
            Event::Appended {
                tab: 5,
                result,
                more,
                ceiling: false,
            } => {
                assert_eq!(result.rows.len(), 1200 - FIRST_FETCH);
                assert!(!more, "the table is exhausted");
            }
            other => panic!("expected more rows for tab 5, got {}", name(&other)),
        }

        // A statement of any tab closes the cursor on the server; the owner is told, not left guessing.
        p.send(Cmd::Execute {
            tab: 5,
            sql: format!("SELECT id FROM {q} ORDER BY id"),
        });
        assert!(matches!(
            p.next(),
            Event::Result {
                tab: 5,
                more: true,
                ..
            }
        ));
        p.send(page(3, schema, table, Position::First, 0));
        assert!(matches!(p.next(), Event::Result { tab: 3, .. }));
        p.send(Cmd::More { tab: 5, rows: None });
        match p.next() {
            Event::Failed { tab: 5, message } => assert!(message.contains("gone"), "{message}"),
            other => panic!("the cursor of tab 5 was closed, got {}", name(&other)),
        }

        // Saving: tab 3 stages an update; the answer names tab 3, and the value is there on the next read.
        p.send(Cmd::Apply {
            tab: 3,
            schema: schema.into(),
            table: table.into(),
            info: table_info.clone(),
            changes: vec![Change::Update {
                key: vec![cell("id", "1")].into(),
                set: vec![cell("v", "edited")],
            }],
        });
        match p.next() {
            Event::Saved { tab: 3, applied } => assert_eq!(applied.statements, 1),
            other => panic!("expected Saved for tab 3, got {}", name(&other)),
        }
        p.send(page(3, schema, table, Position::First, 0));
        match p.next() {
            Event::Result { tab: 3, result, .. } => {
                assert_eq!(result.rows[0][1].as_deref(), Some("edited"));
            }
            other => panic!("{}", name(&other)),
        }
        // A save the server refuses (duplicate key) fails in its own tab with the server's own words.
        p.send(Cmd::Apply {
            tab: 4,
            schema: schema.into(),
            table: table.into(),
            info: table_info,
            changes: vec![Change::Insert {
                values: vec![cell("id", "1"), cell("v", "dup")],
            }],
        });
        match p.next() {
            Event::Failed { tab: 4, message } => {
                assert!(
                    message.contains("duplicate") || message.contains("primary key"),
                    "{message}"
                );
            }
            other => panic!("expected a failed save for tab 4, got {}", name(&other)),
        }

        // A mistake in the editor names the tab that made it and keeps the server's text.
        p.send(Cmd::Execute {
            tab: 9,
            sql: "SELEKT 1".into(),
        });
        match p.next() {
            Event::Failed { tab: 9, message } => {
                assert!(message.to_lowercase().contains("selekt"), "{message}");
            }
            other => panic!("expected a failure for tab 9, got {}", name(&other)),
        }
        // ...and the connection is still good.
        assert_eq!(p.run(9, "SELECT 1").rows.len(), 1);

        // Definitions come back for the purpose they were asked for.
        for purpose in [Purpose::Structure, Purpose::NewTab] {
            p.send(Cmd::Definition {
                object: object.clone(),
                purpose,
            });
            match p.next() {
                Event::Definition {
                    purpose: got,
                    text: Ok(text),
                    ..
                } => {
                    assert_eq!(got, purpose);
                    assert!(text.to_uppercase().contains("CREATE TABLE"), "{text}");
                    assert!(text.contains(table), "{text}");
                }
                other => panic!("expected a definition, got {}", name(&other)),
            }
        }

        // The log saw all of it: the statements, and the failures with their messages.
        p.run(7, &format!("DROP TABLE {q}"));
        p.send(Cmd::Disconnect);
        assert!(matches!(p.next(), Event::Disconnected));
        // Log batches that arrived after the last event are still queued behind it.
        while let Ok(Event::Log(entries)) = p.worker.events.recv_timeout(Duration::from_millis(300))
        {
            p.log.extend(entries);
        }
        assert!(
            p.log.iter().any(|e| e.sql.contains("generate_series")),
            "the INSERT is in the log"
        );
        assert!(
            p.log
                .iter()
                .any(|e| e.sql == "SELEKT 1" && e.error.is_some()),
            "a failed statement is logged with its error"
        );
        assert!(
            p.log.iter().any(|e| e.sql.starts_with("UPDATE")),
            "the saved edit is logged"
        );

        // After a disconnect there is no connection to ask.
        p.send(page(3, schema, table, Position::First, 0));
        match p.next() {
            Event::Error(message) => assert_eq!(message, "not connected"),
            other => panic!("expected 'not connected', got {}", name(&other)),
        }
    }

    #[test]
    fn a_postgres_session_runs_through_the_worker() {
        session(postgres(), "public", "worker_proto_pg");
    }

    #[test]
    fn a_cratedb_session_runs_through_the_worker() {
        session(cratedb(), "doc", "worker_proto_crate");
    }

    /// The server drops the connection under a session: the failing command is reported in its tab, the worker says
    /// the connection is lost (once), later commands are refused clearly, and a new Connect carries on.
    #[test]
    fn a_dropped_connection_is_reported_and_can_be_replaced() {
        let mut p = Probe::new();
        if connect(&mut p, postgres()).is_none() {
            return;
        }
        let pid = p.run(1, "SELECT pg_backend_pid()").rows[0][0]
            .clone()
            .unwrap();
        // A second session ends the first one's backend.
        let mut killer = Probe::new();
        assert!(connect(&mut killer, postgres()).is_some());
        killer.run(1, &format!("SELECT pg_terminate_backend({pid})"));

        p.send(Cmd::Execute {
            tab: 2,
            sql: "SELECT 1".into(),
        });
        match p.next() {
            Event::Failed { tab: 2, message } => assert!(!message.is_empty()),
            other => panic!("expected the command to fail, got {}", name(&other)),
        }
        match p.next() {
            Event::Lost(message) => assert!(message.contains("closed"), "{message}"),
            other => panic!("expected Lost, got {}", name(&other)),
        }
        // Nothing else is said about it, and a command now gets a plain answer.
        p.send(Cmd::Execute {
            tab: 2,
            sql: "SELECT 1".into(),
        });
        match p.next() {
            Event::Error(message) => assert_eq!(message, "not connected"),
            other => panic!("expected 'not connected', got {}", name(&other)),
        }
        // Reconnecting is an ordinary Connect, and the session works again.
        assert!(connect(&mut p, postgres()).is_some());
        assert_eq!(p.run(2, "SELECT 1").rows.len(), 1);
    }

    /// A schema created after connecting shows up when the explorer is refreshed, without reconnecting.
    #[test]
    fn a_refresh_finds_what_was_created_since_connecting() {
        for (profile, schema, table) in [
            (postgres(), "worker_new_schema", "t"),
            (cratedb(), "worker_new_schema", "t"),
        ] {
            let mut p = Probe::new();
            let dialect = profile.dialect;
            let Some((before, _)) = connect(&mut p, profile) else {
                continue;
            };
            assert!(!before.iter().any(|c| c == schema), "{before:?}");
            if dialect == Dialect::Postgres {
                p.run(1, &format!("CREATE SCHEMA IF NOT EXISTS {schema}"));
            }
            p.run(
                1,
                &format!("CREATE TABLE {schema}.{table} (id INT PRIMARY KEY)"),
            );
            p.send(Cmd::Refresh);
            match p.next() {
                Event::Containers { containers, .. } => {
                    assert!(containers.iter().any(|c| c == schema), "{containers:?}");
                }
                other => panic!("expected Containers, got {}", name(&other)),
            }
            p.run(1, &format!("DROP TABLE {schema}.{table}"));
            if dialect == Dialect::Postgres {
                p.run(1, &format!("DROP SCHEMA {schema}"));
            }
        }
    }

    #[test]
    fn a_wrong_password_is_an_error_not_a_hang() {
        let mut p = Probe::new();
        let mut profile = postgres();
        profile.name = "worker-wrong-password".into();
        profile.port = 5435; // the TLS server, which insists on a password
        profile.password = Some("definitely wrong".into());
        p.send(Cmd::Connect { profile, ssh: None });
        match p.next() {
            Event::Error(message) => assert!(!message.is_empty()),
            // No server on 5435 (or it accepted): nothing to assert here.
            Event::Connected { .. } => eprintln!("5435 accepted any password; skipping"),
            other => panic!("{}", name(&other)),
        }
    }
}
