# Drivers

A driver is everything that is specific to one kind of database. The app does not know the names "PostgreSQL" or "CrateDB":
the picker, the sidebar, the connection defaults, the import of URLs and the config file all ask the driver registry.

## What a driver says

`dibi_db::Driver` (`crates/dibi-db/src/driver.rs`), one module each in `crates/dibi-db/src/drivers/`:

| Method | Used for |
|---|---|
| `id`, `name`, `note`, `badge` | config file, picker tile, list rows |
| `dialect` | the key the rest of the code still switches on (see "Limits") |
| `defaults` | port, user and database a new connection starts with |
| `database_hint`, `url_schemes` | the Database field's hint; which `scheme://` imports as this driver |
| `explorer` | the shape of the object tree (below) |
| `default_container` | which container starts open in the sidebar (`public`, `doc`) |
| `containers`, `objects`, `definition` | listing the tree and printing a definition |
| `databases` | databases on the server that can be switched to (empty when there is one) |

### The explorer

Different databases have different trees, so the sidebar is built from the driver's description, not from a fixed
"Tables and Functions":

```
[Databases]                    only if the driver lists more than one (PostgreSQL)
  container                    "Schemas": doc, foo, bar on CrateDB; public, reports on PostgreSQL
    kind folder                one per ObjectKind: Tables, Views, Foreign tables, Functions, ...
      object                   double-click: browse its rows (Open::Rows) or show its definition (Open::Definition)
```

An `ObjectKind` is `{ id, label, icon, open, writable, has_definition }`. `writable: false` makes the page read-only (a view has no
row identity); `has_definition` adds "Show definition" to the context menu. With one container the container level is flattened away.
Folders load when opened. While searching, every folder loads and folders without a match are hidden.

| | PostgreSQL | CrateDB |
|---|---|---|
| Above the schemas | `Databases` (switch without going back to the launcher) | nothing (one database per cluster) |
| Containers | schemas except `pg_*`, `information_schema` | schemas except `sys`, `pg_catalog`, `information_schema`, `blob` (so `doc`, `foo`, `bar`, ...) |
| Kinds | Tables, Views (plain and materialized), Functions (functions, procedures, aggregates) | Tables, Views, Foreign tables, Functions (user-defined only; built-ins are not catalogued) |
| Definitions | tables (`CREATE TABLE` built from the catalog: columns, defaults, identity, generated, constraints, indexes), views, functions | tables (`SHOW CREATE TABLE`), views, functions |

Verified by integration tests against live servers (`each_driver_describes_its_own_tree`,
`cratedb_lists_every_user_schema_as_a_container_with_its_objects`, `postgres_lists_schemas_tables_views_functions_and_databases`):
that a view in `foo` does not appear under `bar`, that two functions with one name are told apart by their arguments, that the
CrateDB definition the app prints is accepted back by the server, and that aggregates say they have no definition instead of failing.

## Adding a driver

1. Add `drivers/<name>.rs` with a unit struct implementing `Driver`, and a Cargo feature for it in `crates/dibi-db/Cargo.toml`.
2. Register it in `driver::drivers()` behind `#[cfg(feature = "<name>")]`.
3. Add its `Dialect` variant (see "Limits").
4. Write the integration test the same way as the existing three: containers, each kind, a definition, and the things that make
   it different.

Nothing in `apps/dibi-app` changes: the picker, sidebar, defaults, URL import and config id all come from the registry.

## Limits, honestly

- A driver still works on a PostgreSQL-protocol `Connection` (`tokio-postgres`). MySQL, SQLite, ClickHouse and the like need
  `Connection` (execute, paging, cursors, edits, cancel) to become a trait first; that is the real work, and it is not done.
  A PostgreSQL-compatible database (Cockroach, Redshift, Timescale, Yugabyte, QuestDB) needs only a driver.
- `Dialect` is still an enum that `Connection`, `TableInfo` and the write path match on (CrateDB has no transactions, `_id` identity,
  `ON CONFLICT` inserts). Those rules should move behind the driver as well.
- Drivers are compiled in. A driver that is not compiled in would need the same trait over a subprocess and JSON-RPC
  (docs/competitors.md); nothing of that exists.
- Sequences, indexes, triggers, types and users are not kinds yet, for either driver.
