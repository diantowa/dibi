# Competitor analysis

Goal: DiBi replaces DBeaver for daily work, with TablePlus's simplicity and enough of DataGrip's power
to feel like an IDE. Rust only, native, fast start.

Sources are marked. Items marked *(own knowledge)* are not from the searches below and should be re-checked
before they drive a decision.

## The three reference tools

| | TablePlus | DBeaver | DataGrip |
|---|---|---|---|
| Identity | Fast, native, simple | Free, open source, many databases, admin tools | JetBrains SQL IDE |
| Strength | Quick daily querying and editing | Breadth: drivers, ER diagrams, data transfer, SSH | Schema-aware completion, refactoring, diff |
| Weakness | Few databases (mainly MySQL, PostgreSQL, SQLite, Redis per one review), no IDE depth | Heavy Java/Eclipse UI, busy | Paid, heavy, JVM |

Sources: [DEV Community comparison](https://dev.to/_6638a39c349d7e9c85ee20/best-database-gui-tools-2026-tableplus-vs-dbeaver-vs-beekeeper-vs-datagrip-5enj),
[TablePlus's own comparison](https://tableplus.com/blog/2018/10/dbeaver-vs-datagrip-vs-tableplus.html). Third-party
prices disagree, so none are quoted here.

## What TablePlus does (the bar for "easy")

From the [TablePlus docs](https://docs.tableplus.com/gui-tools/working-with-table/row) and
[toolbar docs](https://docs.tableplus.com/gui-tools/the-interface/toolbar):

- **Staged edits.** Double-click a cell to edit. Nothing is sent to the server until you commit (Cmd+S). The action
  control has **Commit / Preview SQL / Discard**. This is the single most important behaviour to copy: edit freely,
  review the generated SQL, then commit as one unit.
- **Safe mode levels** (silent, alert, safe, with password prompt). Prevents wrong-environment mistakes on production
  connections.
- **Quick filter** on the grid (Cmd+F), multiple filters.
- **Right sidebar** row/cell detail view, toggled with Space.
- Autocomplete in the query editor.

## What DataGrip does (the bar for "powerful")

From the [DataGrip features page](https://jetbrains.com/datagrip/features):

- Data editor: add, remove, edit, **clone** rows; navigate by **foreign keys**; text search across displayed data.
- Context-sensitive, schema-aware completion (tables, FKs, objects defined in the script itself).
- Inspections, on-the-fly error highlighting, quick-fixes, refactoring (rename across scripts).
- **Schema diff** with migration script generation; compare tables or query results.
- Introspection with configurable levels, console with local history.

## What DBeaver does (the bar for "replacement")

From the [DBeaver features page](https://dbeaver.com/features/):

- Many drivers, plus a **Driver Manager** to add custom drivers.
- SSH tunnels (multi-jump), SOCKS proxy.
- **Data transfer**: import CSV with column mapping, export CSV/XML/JSON/HTML, saved and scheduled tasks.
- ER diagrams for a schema or one table with its neighbours.
- Metadata editor (create and alter objects through a UI).

DBeaver's extension mechanism (Eclipse plugins, *own knowledge*) is the reason it supports so many databases, and the
reason it is heavy. We copy the idea (drivers are plugins), not the implementation.

## Feature matrix and DiBi priority

P0 = needed before we can claim "CrateDB CRUD works". P1 = needed to replace DBeaver for a daily user.
P2 = differentiators and long tail.

| Feature | TablePlus | DBeaver | DataGrip | DiBi | Priority |
|---|---|---|---|---|---|
| Connection list, saved profiles, secrets in keyring | yes | yes | yes | no | P0 |
| Schema/table tree | yes | yes | yes | basic | P0 |
| Paged grid, column resize | yes | yes | yes | basic | P0 |
| **Staged cell edit, insert, delete, clone row** | yes | yes | yes | no | **P0** |
| **Preview generated SQL, commit, discard** | yes | partial | yes | no | **P0** |
| Row identity by primary key (refuse unsafe edits) | yes | yes | yes | PG only | P0 |
| NULL vs empty string vs default, type-aware editors | yes | yes | yes | no | P0 |
| SQL editor, run selection, multiple tabs, history | yes | yes | yes | single | P1 |
| Quick filter and sort on grid (server-side) | yes | yes | yes | no | P1 |
| Syntax highlighting, schema-aware completion | yes | yes | yes | no | P1 |
| Table structure view (columns, keys, indexes, DDL) | yes | yes | yes | no | P1 |
| Export results (CSV, JSON, SQL INSERT) | yes | yes | yes | no | P1 |
| Import CSV | yes | yes | yes | no | P1 |
| TLS and SSH tunnel | yes | yes | yes | no | P1 |
| Safe mode / read-only connections | yes | partial | partial | no | P1 |
| Foreign-key navigation | yes | yes | yes | no | P1 |
| Command palette, keyboard-first | yes | no | yes | no | P1 |
| ER diagram | no | yes | yes | no | P2 |
| Schema diff and migrations | no | yes | yes | no | P2 |
| Query plan viewer | yes | yes | yes | no | P2 |
| Refactoring | no | no | yes | no | P2 |
| Plugins / user drivers | no | yes | partial | no | P1 (design now) |

## Plugin and driver strategy

Two different things get called "plugin":

1. **A database driver/dialect.** For us most databases are not new protocols. CrateDB, PostgreSQL, Redshift,
   Timescale, Cockroach, YugabyteDB all speak the PostgreSQL wire protocol, so a "driver" is mostly a **dialect**:
   catalog queries, identifier rules, type formatting, what writes are allowed. MySQL/MariaDB (`mysql_async` or
   `sqlx`), SQLite (`rusqlite`), ClickHouse (HTTP) each need a real protocol client.
2. **A UI/feature extension** (themes, exporters, visualisations). Lower priority.

Rust offers three mechanisms (from this [overview of options](https://bytecodealliance.org/articles/plumbers-day-1) and
the [Rust plugin trade-off discussion](https://news.lavx.hu/article/the-rust-plugin-puzzle-navigating-trade-offs-in-extensible-system-design)):

| Mechanism | Pro | Con |
|---|---|---|
| Compile-time crates behind a `Driver` trait + Cargo features | Simplest, fastest, type-safe | Users cannot add drivers without rebuilding |
| Wasm components (wasmtime) | Sandboxed, polyglot | Wasm sockets/async still maturing, extra weight |
| Subprocess JSON-RPC | Strongest isolation, any language | We build and version the IPC ourselves |
| `dylib` / `abi_stable` | Native speed | Rust has no stable ABI; unsafe; poor fit for complex data |

**Decision.** Phase 1 (now): a `Driver` trait inside `dibi-db`; each database is a module behind a Cargo feature.
That gives clean seams and dialect reuse (CrateDB and PostgreSQL share one wire client). Phase 2: if user-installed
drivers are demanded, expose the same trait over **subprocess JSON-RPC** (stdio), because a database driver is
I/O bound and the call overhead is irrelevant, while crash isolation and language freedom are valuable. Wasm and
`dylib` are not worth their cost for this workload.

## Positioning

- Start fast and stay small: a single native binary, no JVM. This is the TablePlus half.
- Safe by default: staged edits, SQL preview, read-only and safe-mode connections.
- Honest about the database: dialect knowledge lives in the driver (CrateDB gets first-class treatment because it is
  the target the DBeaver generic-PostgreSQL path serves poorly: objects, arrays, refresh semantics, no transactions).
- Keyboard-first with a command palette, which is the DataGrip half without the IDE weight.
