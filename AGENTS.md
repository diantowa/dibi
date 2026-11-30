# DiBi

DiBi (ディービー) is a native, Rust-only database client — an alternative to DBeaver. Successor to [haya](https://github.com/diantowa/haya): the Tauri/Svelte shell is gone, the UI is pure Rust on egui/eframe. **Everything is written in Rust. No web frontend, no JS toolchain.**

Cargo workspace at the repo root:

- `crates/dibi-db` — database layer (ported from `haya-db`): connections, schema discovery, paged reads, bounded SQL execution, row edits. No UI dependencies.
- `crates/dibi-core` — business logic, **no UI dependencies** (no egui, no threads): saved connections and their file format (`config`), the password vault (`vault`), export to CSV/TSV/JSON/INSERT (`export`), the dangerous-statement check (`guard`), DBeaver import (`dbeaver`, with the small `json` reader). A rule that does not need a window belongs here, tested without one.
- `apps/dibi-app` — the egui app (binary `dibi-app`). `worker.rs` owns a Tokio runtime and talks to the UI through a command/event channel; `app.rs` is the UI.

## The family of projects

DiBi is **one app** in a family. **Focus on DiBi**: do not start work in the other repos unless asked.

| Project | Role | State |
|---|---|---|
| **DiBi** (this repo) | The database app: engine (`crates/dibi-db` + `crates/dibi-core`) and the egui front end (`apps/dibi-app`), one monorepo | Active. The only thing being developed now |
| **Haya** (`../haya`, branch `egui`) | Native egui workspace app. Has its own smaller `haya-db` | Separate project. Meant to use DiBi's engine too, so the two engines become one |
| **haya-libs** (`../haya-libs`) | Shared egui blocks for Haya (`haya-ui` palette) | Exists. Oikaze overlaps it; reconcile before duplicating |
| **Oikaze** (`../oikaze`) | Tailwind-vocabulary styling for egui | Boilerplate only, uncommitted |
| **Chikara, Kumiki, Honegumi** | Headless UI behaviour, ready-made components, terminal styling | **Paused.** Empty repos. Extract from a real DiBi need, never invent ahead of one |

## Architecture direction: engine, TUI, GUI

One **engine** (`dibi-db` + `dibi-core`) and separate front ends over it. Today the only front end is the egui GUI (`apps/dibi-app`); a **TUI** is planned. The engine is meant to become its own installable repository that any front end depends on, so:

- The engine never depends on a front end, and never learns which one is calling. No egui/eframe/ratatui type, no window, no UI thread in it.
- Everything a front end needs (connect, browse, edit, export, import, vault) is a function or trait in the engine. A front end only draws and forwards input; if a second front end would have to copy a rule, that rule is in the wrong crate.
- The engine's size and dependency budget is judged on its own (see the budget below). A front end adds its own cost and is judged separately.

## Product goal: the lightest database tool

DiBi exists because DBeaver-class tools (JVM) sit on 1-2 GB and make the machine feel slow. Lightness is a feature, not a nice-to-have, and every change is judged against it.

Budget (checked by `scripts/measure-memory.sh`, which fails above it):

- Peak RSS with a connection and a table open: **150 MiB** ceiling under software rendering (last measured 115 MiB; a GPU machine shows less). Target: under 80 MiB on a real GPU.
- Release binary: the **12 MiB ceiling is for the engine** (`dibi-db` + `dibi-core` and the dependencies they pull in), not for a front end. The GUI is reported beside it but is not part of that budget. Last measured for the whole `dibi-app` binary (GUI + engine) on macOS: 7.13 MiB, then 6.08 MiB after `panic = "abort"` and `opt-level = "s"` on the engine crates only (GUI and egui stay at opt-level 3, so drawing keeps its speed). Linux with x11 and wayland measured 10.9 MiB before that change; re-measure there. `lto = "fat"` stays (thin LTO was 11.9 MiB). Threads at most 12 (12 now). A headless engine binary to measure the engine alone does not exist yet (docs/TODO.md).
- No JVM, no web runtime, no embedded browser, no Python. Renderer is `glow`, not `wgpu` (wgpu cost +13 MiB RSS and +9 MiB binary). eframe default features are off; do not turn `accesskit`, `system_fonts` or `web_screen_reader` back on without measuring (screen-reader support is a known gap, tracked in docs/TODO.md).
- The UI repaints on events only; never request continuous repaint. The database worker is one OS thread on a current-thread Tokio runtime.
- Results are capped and paged; a new dependency must justify its size. Run `cargo bloat`/`cargo tree` before adding one.

## Rules

- **Logic and UI are separate.** `dibi-core` and `dibi-db` decide; `apps/dibi-app` draws and forwards input. New behaviour goes in as a function or trait in core with unit tests, and the UI calls it. Depend on traits (`PasswordStore`, `Exporter`), not on a concrete store or format, so a new one is an addition and not an edit (open/closed, dependency inversion). A `connections.rs`-style screen may hold *state of the screen*, never a rule.

- Rust edition 2024. The UI thread must never block on the network or disk: send a `Cmd` to the worker, read `Event`s in `App::logic`.
- Every generated SQL identifier goes through `dibi_db::quote_ident`, every value through `literal`/`value_literal`. Never splice raw names or text into SQL.
- Dialect differences (default schema, catalog queries, identifier rules) live in `dibi-db`, not in the UI.
- Passwords stay in memory in `Profile`; persisting them is the app's job and goes through `PasswordStore` (`vault.rs`: an AES-256-GCM file with its own per-installation key, like DBeaver's encrypted `credentials-config.json` but without a shared hardcoded key). Never plaintext config, and not the macOS keychain: it asks for the login password again on every new unsigned build.
- Result sets are capped (`ROW_CAP`) and tables are paged (`PAGE_SIZE`); never load an unbounded result into memory.

## Commands

- Run: `cargo run -p dibi-app`
- Test: `DIBI_REQUIRE_DB=1 cargo test --workspace` (the live tests in `crates/dibi-db/tests` and the worker tests need PostgreSQL on `localhost:5434` and CrateDB on `localhost:5433`; they skip a missing server unless `DIBI_REQUIRE_DB=1` is set, which CI and agents should set). What each test proves, on which engine: `docs/testing.md`.
- The real window on both engines: `scripts/gui-smoke.sh` (Xvfb + xdotool, asserts through the statement trace and the database).
- Memory: `cargo build --release -p dibi-app && scripts/measure-memory.sh` (needs xvfb, xdotool and a CrateDB with `doc.demo_people`)
- Lint: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets`
- Release: set `version` in `Cargo.toml`, commit, push a tag `v<version>`; `.github/workflows/release.yml` builds macOS and Windows and publishes the release
  (a pre-release while 0.x); run it by hand with `tag` to rebuild the files of an existing release. The macOS `.dmg` alone:
  `scripts/package-macos.sh` (output in `dist/`); the Windows installer is `scripts/dibi-setup.iss` (Inno Setup).

## Huge tables (tall and wide)

The target is CrateDB tables with millions of rows or hundreds of columns, where other tools wait minutes to an hour. Numbers and method: `docs/performance.md`. Rules that keep it fast:

- Never download what will be thrown away: a capped read is cancelled on the server (`is_read_only` guards this; never extend it to a statement that can write).
- Table pages are read by primary key (`Position::After/Before/Last/At`), not `OFFSET`, which is 20-40x slower deep into a table. Tables without a key fall back to `OFFSET`.
- The grid draws only the rows and columns in view (`visible_rows`, `visible_cols`); do not go back to a widget per cell.
- Scrolling within `LOOKAHEAD_ROWS` of the last loaded row asks for the next batch (`GridEvent::NearEnd`, `App::load_next`): a table batch is `Cmd::Page { append: true }`, sized by `worker::load_rows` / `append_rows`: the user's rows-per-load setting (`settings.conf`, `rows_per_load`, shown as the Rows box in the pager and under a query result), or when it is auto, by cells, not rows (a 900-column table gets hundreds of rows, a narrow one thousands; pager pages are at most `PAGE_SIZE`). One read never exceeds `MAX_RESULT_CELLS`, and a batch is cut to the room left; at zero the pager's Next moves the window. Never load while a statement is running or the tab shows an error, or a failing read repeats every frame.
- Cells are cut at `CELL_CAP` and cut cells are read-only.
- A query result is limited to `MAX_RESULT_CELLS` (measured ~65 bytes per cell); a larger limit must be re-measured against the 150 MiB budget with `scripts/measure-memory.sh` and a "Load more" run.
- Plain reads typed in the editor go through a server-side cursor (`declare_cursor`/`fetch_more`); anything that is not `is_read_only` runs normally. Table filters go through `validate_filter`.
- Re-run `cargo run --release -p dibi-db --example bench` (data from `scripts/bench-data.sh`) after touching paging, `run_with` or the grid, and update the table in docs/performance.md if numbers move.
- `DIBI_TRACE=1` prints every statement `dibi-db` sends.

## CrateDB and PostgreSQL

Both go through the PostgreSQL wire protocol (`tokio-postgres`, simple query). Do not use CrateDB's HTTP endpoint. Verified against CrateDB 6.5.0 and PostgreSQL 16:

- CrateDB has no transactions and no `INSERT ... DEFAULT VALUES`; `Connection::apply` sends one statement per message, runs PostgreSQL batches in a transaction, and for CrateDB reports "N of M saved" on failure.
- Row identity is `TableInfo::identity`: primary key columns, or CrateDB's `_id` for tables without one (`Identity::RowId`). Never `_docid`, and never range-compare `_id`. `Connection::page` reads `_seq_no`/`_primary_term` (and `_id`) into `QueryResult::row_meta`, and `Change::Update/Delete` add `AND "_seq_no" = n AND "_primary_term" = t`, so a row changed by someone else is refused instead of overwritten. Do not guard with old column values; CrateDB evaluates those against a stale snapshot.
- Columns the server will not update (primary key, clustered-by, partitioned-by, generated) are read-only on existing rows; array cells too, because CrateDB prints arrays lossy.
- Cells are written through `TableInfo::value_sql`: scalars as quoted literals, arrays as `ARRAY[...]`, `geo_point` as `POINT (x y)`, GeoJSON via `::object`.
- CrateDB refreshes about once a second, so `apply` runs `REFRESH TABLE` after writes.
- Without `ORDER BY`, CrateDB returns rows in unstable order; page queries must order by the primary key.
- A CrateDB node with little free disk (above the 90% high watermark) never allocates shards, so `CREATE TABLE` hangs 30 s and returns "not acknowledged". Fix the test server with `SET GLOBAL TRANSIENT "cluster.routing.allocation.disk.watermark.high" = '1gb'` (and `.low`, `.flood_stage`).
- An execution-time error on a CrateDB `INSERT` is sometimes never delivered, so inserts use `ON CONFLICT (pk) DO NOTHING` and writes have a 60 s timeout that drops the connection (docs/performance.md).
- Server errors must keep the server's own text; `dibi_db::describe` extracts it (the driver's `Display` is just "db error").
- Detailed findings: `docs/cratedb.md`.

## Connections

Settings, file format, what each setting does and how it was verified: `docs/connections.md`. Rules:

- `config.rs` is the model and the file format; `connections.rs` is the manager UI (list, picker, form, import); `welcome.rs` draws the connection sidebar (search control; one line per connection, the same on the launcher and beside an open connection, where a double-click switches; ungrouped first, then each group under a foldable header), the start panel (mark, New connection, Import) and the picker; `titlebar.rs` is the macOS title bar the app draws itself (traffic lights float over the first row of every screen); `tunnel.rs` runs the system `ssh`. Passwords are saved only when the user ticks "Save password" (or in the password prompt), and only into the vault (`vault.rs`); `connections.conf` and exports never contain them.
- TLS is rustls with the `ring` provider (`dibi-db/src/tls.rs`). `Connection::is_encrypted` must reflect what was negotiated, not what was configured.
- Safe mode is enforced in the app (`run_editor`, `commit`, grid editing) and, on PostgreSQL, by the server (`default_transaction_read_only`). Any new way to run SQL must go through the same guard.
- The SSH and TLS tests need servers (`DIBI_SSH_TEST=1`, a TLS PostgreSQL on 5435); setup is in docs/connections.md.

## Editing

`docs/editing.md`. **Edits are staged, never sent on a keystroke.** Every edit goes through `Edits` (`set_text`, `set_null`, `use_default`, `revert`) and only `Commit` sends it. Whether a field may be edited is `Edits::lock_reason`, used by the grid and by the Details panel (`details.rs`), so a field is locked for the same reason in both. A staged edit must always be visible: the cell, the Details field, the table in the Schema panel, the edit bar's count, and the Changes panel (`changes.rs`) with its count in the title bar.

## Drivers and the sidebar

`docs/drivers.md`. The app must not name a database: ask `dibi_db::for_dialect` / `drivers()` for names, badges, defaults, URL schemes, hints and the explorer tree. The Schema panel (`explorer.rs`) is built from `Driver::explorer()` (containers, then one folder per `ObjectKind`), so a database with other object kinds needs a driver, not a UI change. A view or foreign table must be opened with `writable: false`. Syntax highlighting is `sql_highlight.rs` (tokenizer plus colours, no library); it must cover its input exactly (a test guards that).

## Workspace: tabs and the console

`docs/workspace.md`. Every table, SQL editor and explorer list is a **tab** (`tabs.rs`) with its own result, staged edits, selection and
filter; the tab on screen lives in `TabSet::cur`, so app code reads `self.tabs.cur.result` and friends. Every worker command of a tab carries
its `tab` id and the answer carries it back: route events with `TabSet::by_id`, never assume the answer is for the tab on screen.
Layout: the sidebar on the left moves between connections, the title bar holds the tabs, one panel on the right at a time
(Schema, Details, Changes). SQL that is not a result goes in the **console** (`console.rs`): Log, Structure. A new way to run SQL must show up
in the log (it does if it goes through `dibi-db`) and a new kind of staged change must show up in the Changes panel (`changes.rs`). Open tabs are capped (`MAX_TABS`) for the memory budget.

## Tests

New behaviour gets a live test on **both** engines before it is called done (`docs/testing.md`). Types and awkward names go in `types.rs` / `shapes.rs`;
anything the UI sends the worker goes in the worker tests; a user-visible flow goes in `scripts/gui-smoke.sh`. A connection that drops is `Event::Lost`,
not `Event::Disconnected`: the tabs and their staged edits stay, and the user reconnects.

## Notes

- GUI smoke tests drive the real window with `xvfb-run` + `xdotool` (needs `libxkbcommon-x11-0`, `mesa-vulkan-drivers` is not needed for glow). Screenshots: `import -window root file.png`.
- eframe/egui 0.37: implement `eframe::App::ui` (not `update`); panels use `egui::Panel::{left,right,top,bottom}(..).show(ui, ..)` and `CentralPanel::show(ui, ..)`.
- Commit messages: imperative subject without a period, a bullet body.

## Docs

- `docs/testing.md` — the test matrix (PostgreSQL and CrateDB), how to run it, what it found
- `docs/workspace.md` — tabs, the query editor and the console
- `docs/competitors.md` — DBeaver, TablePlus, DataGrip analysis, feature priorities, plugin/driver strategy
- `docs/cratedb.md` — CrateDB behaviour over the PostgreSQL wire protocol (verified live)
- `docs/TODO.md` — open work
