# Testing: what is verified, on which engine, and how to run it

Everything below runs against **real servers**: PostgreSQL 16 and CrateDB 6.5.0 through the PostgreSQL wire protocol. Nothing is mocked,
because the bugs that matter here are the servers' own habits (how a type prints, what a refresh does, which error never arrives).

## Running it

| What | Command | Needs |
|---|---|---|
| Everything (unit + live) | `DIBI_REQUIRE_DB=1 cargo test --workspace` | PostgreSQL on `localhost:5434` (user `postgres`, password `dibi`, database `dibi`), CrateDB on `localhost:5433` |
| Lint | `cargo fmt --all -- --check && cargo clippy --workspace --all-targets` | |
| The real window, both engines | `scripts/gui-smoke.sh` (or `... postgres` / `... cratedb`) | Xvfb, xdotool, ImageMagick `import`, psql, `target/release/dibi-app` or `BIN=target/debug/dibi-app` |
| Memory and binary size | `cargo build --release -p dibi-app && scripts/measure-memory.sh` | xvfb-run, xdotool, CrateDB with `doc.demo_people` |
| Speed on 3M rows / 901 columns | `cargo run --release -p dibi-db --example bench` | `scripts/bench-data.sh` |
| TLS and SSH | `DIBI_SSH_TEST=1 ...` and a TLS PostgreSQL on 5435 | docs/connections.md |

Without `DIBI_REQUIRE_DB=1` a missing server skips its tests (a laptop without Docker still runs the unit tests); with it, a missing server
fails the run. Agents and CI set it.

Bringing the servers back after a restart of the sandbox: start `dockerd --iptables=false --bridge=none`, `docker start crate pg pgtls`, and
re-apply the CrateDB disk watermarks (`SET GLOBAL PERSISTENT "cluster.routing.allocation.disk.watermark.{low,high,flood_stage}" = '1gb'`);
otherwise `CREATE TABLE` waits 30 s and fails. `GUI` runs need the PostgreSQL server to trust `127.0.0.1` (the test container does).

## The matrix

`PG` is PostgreSQL, `CR` is CrateDB. A tick means a test asserts it on that engine.

| Area | PG | CR | Where |
|---|:-:|:-:|---|
| Connect, version, TLS modes, read-only, bootstrap SQL, cancel | ✓ | ✓ | `dibi-db/tests/integration.rs` |
| Explorer: schemas, tables, views, functions, databases | ✓ | ✓ | `integration.rs` |
| Staged CRUD: insert (NULL, quotes), update, delete, stale row refused, failed batch (rollback on PG, partial on CR) | ✓ | ✓ | `integration.rs` |
| CrateDB concurrency guard (`_seq_no`, `_primary_term`), edits by `_id` for tables without a key | | ✓ | `integration.rs` |
| Keyset paging both ways, compound keys, sort, filter, `Last`, server-side cap, cursor and "load more", huge result | ✓ | ✓ | `integration.rs` |
| **Types**: every common column type written, read back, saved again unchanged, set to NULL, one row per column and all columns at once (32 PG types, 18 CR types) | ✓ | ✓ | `dibi-db/tests/types.rs` |
| **Names and shapes**: mixed case, spaces (PG), unicode, reserved words, other schemas, brackets in names (PG), object sub-columns (CR) | ✓ | ✓ | `dibi-db/tests/shapes.rs` |
| Composite key edited and deleted whole; half a key refused | ✓ | ✓ | `shapes.rs` |
| No-key table never edits every row (PG refuses, CR uses `_id`) | ✓ | ✓ | `shapes.rs` |
| Empty table keeps its columns, accepts a first row | ✓ | ✓ | `shapes.rs` |
| Views and materialized views readable | ✓ | | `shapes.rs` |
| NULL vs empty string vs whitespace, 3,000-character text, SQL-looking text, emoji | ✓ | ✓ | `shapes.rs` |
| PostgreSQL `CREATE TABLE` printed from the catalog runs again and round-trips | ✓ | | `integration.rs` |
| Statement log: order, errors, 4 KiB cut, rows touched by a write | ✓ | ✓ | `integration.rs` |
| Connection dropped by the server is detected (`is_closed`) | ✓ | | `dibi-db/tests/lost.rs` |
| **Worker protocol** (what the UI sends and waits for): connect, objects, pages, streamed result, "load more", cursor owned by one tab, save, failed save, editor error, both definition purposes, log, disconnect | ✓ | ✓ | `apps/dibi-app/src/worker.rs` tests |
| Lost connection: failure in its tab, one `Lost`, "not connected" after, reconnect works | ✓ | | `worker.rs` tests |
| Lost connection in the real window: kill the backend, ask for Structure while down, Reconnect; the structure loads and the explorer is read again (this once left both stuck for good) | ✓ | | `scripts/gui-smoke.sh` step 7 |
| Explorer refresh finds a schema created after connecting | ✓ | ✓ | `worker.rs` tests |
| **The real window**: connect, open table in a tab, stage an edit (nothing sent), Ctrl+S sends exactly one `UPDATE`, the database holds it, filter and header sort run on the server, Ctrl+Enter runs only the statement at the cursor, Structure reads the definition, no panic | ✓ | ✓ | `scripts/gui-smoke.sh` |
| Tabs, editor statement splitting, console log/time, grid edits and locks, explorer, config file, connection import | | | unit tests in `apps/dibi-app/src` |

Run by hand and seen in screenshots, not asserted: a staged edit kept and committed after Reconnect (PostgreSQL),
confirm-mode dialog, the Details panel, the Log/Structure pages and the Changes panel.

## What the tests found (and what they settled)

Bugs fixed because a test caught them:

- **CrateDB `float_vector`** prints as `{"1.0","2.0"}` but refuses that text back: editing a vector column failed. `value_sql` now writes it as an array (and accepts `[1, 2]`).
- **PostgreSQL columns with `[` in the name** were dropped from the grid (the filter meant for CrateDB sub-columns ran on both engines).
- **A PostgreSQL table nobody analysed** showed "of ~0" above 100 rows (planner estimate 0 or -1).
- A **write's log line** said "0 rows" (it counted returned rows); it now reports the rows touched.
- After a **lost connection**, the Structure page and explorer folders that were being loaded waited forever (their answer was "not connected", not data). Found by reading the order of events, reproduced in the window, fixed, and pinned by the smoke script (it fails without the fix).

Server behaviour the tests pin down (CrateDB, see docs/cratedb.md): `Long.MAX_VALUE` and `Long.MIN_VALUE` are refused by the server itself even
unquoted; a table or schema name cannot contain a space, quote, `\ < > * ? | , /`; booleans print as `t`/`f`; timestamps as `2026-11-05 10:20:30.000+00`;
integer arrays print their numbers quoted (`{"1","2"}`); `bit(4)` prints as `1010` and takes it back; a plain `INSERT` is visible after the next refresh.
Verified safe: values near 2^53 (`9007199254740993`) survive a `bigint` round trip exactly, quoted or not.

## Rules for new tests

- Use table names with a prefix of their own (`types_`, `shapes_`, `worker_`); tests run in parallel against shared servers.
- A test that touches a server must go through `common::connect_or_skip` (or the worker's `connect`) so `DIBI_REQUIRE_DB` works.
- Assert on what the *server* holds or was sent (the statement trace, `SELECT` afterwards), not on what the code believes it did.
- When a type or a name misbehaves, add the case to `types.rs` / `shapes.rs` first, watch it fail, then fix.
