# TODO

State: PostgreSQL and CrateDB work end to end (connect, browse, filter, sort, page millions of rows, stage edits, commit, query tabs, console,
lost-connection recovery). 164 tests, most of them against live servers; what they prove is in `testing.md`. This file is what is still needed,
**ranked by what stops someone from using DiBi instead of DBeaver every day**. Check a box only with a test (or a line in `scripts/gui-smoke.sh`) behind it.

## 1. Blocks daily use

- [ ] **See and edit a whole long value.** Cells are cut at 4 KiB and cut cells are read-only; CrateDB objects and long text need "load full value" on demand
  (one `SELECT col WHERE key`) in the Details panel, with JSON pretty-printing. Today there is no way to read the rest.
- [ ] **Copy and export results**: the formats exist and are tested (`dibi-core::export`, streaming through `Write`); **still to do: the UI** (Copy as ... on the grid, an Export button with a path box, and feeding rows from the cursor so a query of millions of rows exports in constant memory). A save dialog costs a dependency; a path box costs nothing.
- [ ] **Do not lose work**: the editor text of every query tab, the open tabs, the console and highlighting settings, sidebar width are gone when the window closes.
  Persist them (a small file next to `connections.conf`, mode 0600) and restore them. Add query history (separate from the log, persisted) and saved queries.
- [ ] **Warn about `UPDATE` / `DELETE` without `WHERE`** (and `DROP`, `TRUNCATE`) in the editor, always, not only in confirm mode. The checker exists (`dibi-core::guard`); **still to do: the policy for `DROP`/`TRUNCATE` (`guard::objects`) and calling `guard::analyze` from `run_editor` with a confirm dialog.**
- [x] Saved passwords: encrypted vault (`vault.rs`), "Save password" in the form and the password prompt. Open: optional master password, OS keyring as another `PasswordStore`.
- [ ] **A second connection for browsing**: the one server-side cursor of a connection is closed by any other statement ("Load more" of tab A is lost when tab B runs),
  and a long query blocks the explorer and every other tab. A browse connection (explorer, structure, paging) beside the query connection fixes both; busy state per tab.
- [ ] **Notice a dead connection while idle** (TCP keepalive / a cheap ping), so the banner appears before the next command, with an optional automatic reconnect.
  Today the first command after a drop fails, *then* the banner shows (tested, PostgreSQL; CrateDB follows the same code but is not killed in a test).

## 2. Expected from a DBeaver replacement

- [ ] **Explorer actions**: drop, truncate, rename, create table, copy name, "select top 100", generate `INSERT`/DDL. All through safe mode and the confirm dialog.
- [ ] **Autocomplete** from the explorer's loaded objects and the open table's columns.
- [ ] **`EXPLAIN` / `EXPLAIN ANALYZE`** as a page of the console (PostgreSQL and CrateDB print differently).
- [ ] **More than one connection open at once** (tabs belong to a connection today; the status colour and safe mode must follow the tab).
- [ ] **Import** CSV/JSON (CrateDB `COPY FROM`, PostgreSQL `COPY`) from a file or the clipboard.
- [ ] **Type-aware cell editors** (checkbox for bool, date/time picker, JSON, enum choices from the catalog; formats in cratedb.md section 4), keyboard navigation between cells.
- [ ] **More object kinds** and facts: PostgreSQL indexes, sequences, triggers, extensions, roles, table sizes; CrateDB partitions, shards, blob tables, users, running jobs (`KILL`).
- [ ] Log in **local time** (UTC today: the standard library has no time zone), `BEGIN`/`COMMIT` lines for PostgreSQL batches.
- [ ] Data / Structure switch inside a table tab, editable structure, Beautify SQL, row-limit selector, reorder and reopen tabs, Ctrl+Tab.
- [ ] Import DBeaver `data-sources.json` (**parser done and tested**: `dibi-core::dbeaver`; needs an Import screen entry and a path box; DBeaver's encrypted `credentials-config.json` is not read) and TablePlus exports.

## 3. Platform and project

- [ ] **Windows and macOS**: macOS runs day to day; Windows builds and passes the unit tests in CI (`.github/workflows/release.yml`) but has never been
  used by a person. `tunnel.rs` shells out to `ssh` (Windows has OpenSSH, untested); the smoke scripts are Linux-only.
- [ ] CI: build and unit tests on macOS and Windows run on every push (`release.yml`). Still to add: fmt, clippy, `DIBI_REQUIRE_DB=1 cargo test` with
  PostgreSQL and CrateDB service containers, the size and memory budget checks.
- [ ] Packaging: a `v*` tag publishes a macOS universal `.app` in a `.dmg` (ad hoc signed, `scripts/package-macos.sh`) and a Windows installer
  (`setup.exe`, Inno Setup, per user, `scripts/dibi-setup.iss`). Still to do: an icon, Linux (AppImage/deb), an `.msi` for company deployment, Developer ID signing and notarization, Windows code signing, Homebrew tap / Scoop / winget.
- [ ] Accessibility: `accesskit` is off for memory; measure its cost and decide.
- [ ] **Engine as its own repo/binary**: a headless engine artifact (CLI or library target) so the 12 MiB budget can be measured for the engine alone, then move `dibi-db` + `dibi-core` to a separate installable repository; the GUI and a later TUI depend on it. Needs the `Connection` trait below and no `egui` types anywhere in the engine (true today). The worker (`apps/dibi-app/src/worker.rs`, command/event channel over Tokio) is the natural seam to move into the engine.
- [ ] **Drivers as plugins** (Dibi's plan): `dibi-api` (traits + shared types), one crate per driver (`pgwire` shared by `postgres` and `cratedb`; `mariadb` separate so its ~1.3 MiB stays opt-in), a `dibi` facade whose default features bundle all three, explicit registration (no global magic). Prerequisites: the `Connection` trait below, quoting per dialect (`quote_ident` is hard-coded to double quotes), CrateDB write rules behind the driver. Do it inside this workspace first, then move to Dibi.
- [ ] Make `Connection` a trait so non-PostgreSQL-protocol drivers (MySQL, SQLite) are possible; move the CrateDB write rules behind the driver.
- [ ] Themes (a light theme has not been looked at), client certificates for TLS, SSH password auth, remembered collapsed groups, drag and drop between groups.
- [ ] Explorer header: "Explorer", Refresh and Disconnect crowd each other on a narrow sidebar.

## 4. Test gaps

The matrix in `testing.md` is the ground truth. Not covered yet, in the order they are likely to hurt:

- [ ] **`gui-smoke.sh` clicks by coordinates and predates the current layout** (sidebar of connections, tabs in the title bar, Schema /
  Details / Changes on the right): re-measure its coordinates on Linux, and add switching connection from the sidebar and committing from
  the Changes panel.
- [ ] `gui-smoke.sh`: **add, duplicate and delete a row**, Discard, the column chooser, switching database, the confirm and read-only dialogs, an edit through the Details panel,
  and a staged edit surviving a lost connection (kill the backend, press Commit, Reconnect, Commit again; done by hand, see `testing.md`; the structure-after-reconnect half is automated).
- [ ] The same through **TLS and an SSH tunnel** from the UI (the layers are tested separately: `DIBI_SSH_TEST=1` and port 5435).
- [ ] CrateDB: a **multi-node cluster** over a real network (all numbers so far are one local node); a partitioned table; a table with a `clustered by` column edited through the grid; blob tables.
- [ ] PostgreSQL: partitioned and foreign tables, domains and composite types, `citext`/`hstore`/PostGIS values, very wide tables (`bench` is CrateDB only), tables with millions of rows (paging is only benchmarked on CrateDB).
- [ ] A PostgreSQL row edited by someone else is overwritten (no `_seq_no`-style guard exists); decide whether to guard with `xmin` and test it.
- [ ] Memory with **16 tabs** each holding a large result (the budget is measured with one table open; `MAX_TABS` is a guess until this is run).
- [ ] Long soak: hours open, a thousand statements, constant memory.

## Done

- [x] Staged edits (cell, add, duplicate, delete rows), Preview SQL, Commit (Ctrl+S), Discard; CrateDB-safe writes (per-statement, `REFRESH`, partial-failure report, stale-row detection).
- [x] Details panel with multi-row selection, locked fields with reasons, staged edits marked in the grid, the panel, the tab and the sidebar.
- [x] Driver trait with a driver-described explorer (containers, kinds), registry behind Cargo features, functions, definitions, database switch, search, Refresh (F5).
- [x] Launcher with groups, database picker (Create, Import, New Group), full connection form, import from URLs and files, TLS (4 modes, CA file), SSH tunnel, safe mode, status colour, tag, bootstrap SQL, Test.
- [x] Huge data: cancel capped reads on the server, keyset paging, virtualized grid, column chooser, cell cap, sort, filter and "Load more" with a measured memory ceiling (performance.md).
- [x] Tabs (tables, SQL Query, lists), query editor with line numbers and Run at the cursor, console (Log, Structure, Changes) (workspace.md).
- [x] PostgreSQL `CREATE TABLE` from the catalog, round-trip tested.
- [x] Lost connection: `Event::Lost`, a banner with Reconnect, tabs and staged edits kept, stale errors cleared.
- [x] Type matrix (32 PostgreSQL and 18 CrateDB types), awkward names, composite and missing keys, empty tables, views, defaults and generated columns, NULL against `''` (testing.md).
- [x] Release profile with fat LTO (binary 10.9 MiB), memory budget script, GUI smoke script.
- [x] Saved connections (`~/.config/dibi/connections.conf`, mode 0600, no passwords).
