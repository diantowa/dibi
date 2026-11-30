# CrateDB over the PostgreSQL wire protocol

What a DiBi-style grid client has to know to browse, edit, insert and delete rows in CrateDB using only
the PostgreSQL wire protocol (`tokio-postgres`, `simple_query`, `NoTls`).

- Server under test: **CrateDB 6.5.0** (`select version()` -> `CrateDB 6.5.0 (built 1389abd/NA, Linux ... OpenJDK 64-Bit Server VM 26.0.2.1+1)`), single node, `127.0.0.1:5433`, user `crate`, no password.
- Clients used: `psql` 16.15, a raw protocol-v3 Python client (for exact message sequences), and a Rust probe on `tokio-postgres` 0.7.18 (same crate and version as `dibi-db`).
- Date of the runs: 2026-11-05. All test objects were prefixed `rt_` and have been dropped. `doc.demo_people` (not ours) was left alone.

Tags used on every claim:

- **[verified live]** run against the server above; output quoted (trimmed).
- **[docs only]** taken from the CrateDB documentation, not exercised.
- **[DOCS != LIVE]** the documentation and the 6.5.0 server disagree; the live behaviour is what counts.

Documentation sources. `cratedb.com` is not reachable from the sandbox (DNS blocked), so the docs were read from
the `docs/` tree of `github.com/crate/crate` (master, i.e. 6.6.0-dev, which is a few commits ahead of 6.5.0). Each
`docs/<path>.rst` is published at `https://cratedb.com/docs/crate/reference/en/latest/<path>.html`; the URLs below
are those canonical pages.

| Topic | Page |
|---|---|
| PG wire protocol | https://cratedb.com/docs/crate/reference/en/latest/interfaces/postgres.html |
| System columns | https://cratedb.com/docs/crate/reference/en/latest/general/ddl/system-columns.html |
| Optimistic concurrency | https://cratedb.com/docs/crate/reference/en/latest/general/occ.html |
| INSERT / UPDATE / DELETE | https://cratedb.com/docs/crate/reference/en/latest/sql/statements/insert.html (`update.html`, `delete.html`) |
| Data manipulation | https://cratedb.com/docs/crate/reference/en/latest/general/dml.html |
| Bulk errors | https://cratedb.com/docs/crate/reference/en/latest/interfaces/http.html#bulk-errors |
| REFRESH | https://cratedb.com/docs/crate/reference/en/latest/sql/statements/refresh.html |
| Storage consistency | https://cratedb.com/docs/crate/reference/en/latest/concepts/storage-consistency.html |
| Data types | https://cratedb.com/docs/crate/reference/en/latest/general/ddl/data-types.html |
| Column policy | https://cratedb.com/docs/crate/reference/en/latest/general/ddl/column-policy.html |
| CREATE TABLE (`refresh_interval`) | https://cratedb.com/docs/crate/reference/en/latest/sql/statements/create-table.html |
| Lexical structure / reserved words | https://cratedb.com/docs/crate/reference/en/latest/sql/general/lexical-structure.html |
| information_schema | https://cratedb.com/docs/crate/reference/en/latest/general/information-schema.html |
| sys tables | https://cratedb.com/docs/crate/reference/en/latest/admin/system-information.html |
| KILL / COPY / OPTIMIZE / ANALYZE | https://cratedb.com/docs/crate/reference/en/latest/sql/statements/kill.html (`copy-to.html`, `copy-from.html`, `optimize.html`, `analyze.html`) |
| Session settings | https://cratedb.com/docs/crate/reference/en/latest/config/session.html |
| HBA / auth methods / SSL | https://cratedb.com/docs/crate/reference/en/latest/admin/auth/hba.html (`admin/auth/methods.html`, `admin/ssl.html`) |
| Foreign data wrappers | https://cratedb.com/docs/crate/reference/en/latest/admin/fdw.html |

---

## 0. Key decisions: what dibi-db must do differently for CrateDB

Numbers refer to the sections below. Items marked (code) point at something in `crates/dibi-db` as it stands now.

1. **Startup `database` is the default schema, not ignored.** `database=crate` makes `current_schema()` = `crate` and
   unqualified names fail; `database=doc` (or empty) gives `doc`. (code) `Profile.database`'s comment says CrateDB
   ignores it and the integration profile passes `crate`; for CrateDB pass the default schema (`doc`). Always schema-qualify
   generated SQL anyway. (7)
2. **No transactions: never rely on `BEGIN ... COMMIT`.** `BEGIN`, `START TRANSACTION`, `COMMIT`, `END` are accepted and
   ignored; **`ROLLBACK` and `SAVEPOINT` are syntax errors (42601)**. A `BEGIN; a; b; COMMIT;` string stops at the first
   failing statement and keeps everything before it. Send one statement per message, read the `CommandComplete` count of
   each, and report "N of M saved". (code) `apply()` already does this; keep the PostgreSQL-only transaction path away
   from `Client::transaction()` (its rollback fails on CrateDB). (1)
3. **Row identity:** full primary key equality when there is a PK; otherwise `_id` (auto-generated, stable across
   updates, usable in `WHERE _id = '...'` for UPDATE/DELETE). Never `_docid` (changes on every update/merge). `_id` is
   **equality-only: range predicates on `_id` (`>`, `>=`, `<`) silently return wrong rows.** (3)
4. **Optimistic concurrency:** select `_seq_no` and `_primary_term` with each row and add
   `AND "_seq_no" = n AND "_primary_term" = t` next to the full PK (or `_id`). `UPDATE 0` / `DELETE 0` means someone
   changed or deleted the row. `UPDATE ... RETURNING _seq_no, _primary_term` yields the next token without re-reading.
   Do **not** guard with old column values (`WHERE pk = 1 AND name = 'old'`): extra predicates make UPDATE/DELETE run
   against the last-refresh snapshot and mis-fire both ways. (3, 5)
5. **Zero rows is not success, and multi-row INSERT hides errors.** `UPDATE 0`/`DELETE 0` = stale. A multi-row
   `INSERT ... VALUES (...),(...)` **silently skips rows that fail at execution time** (duplicate PK, NOT NULL,
   varchar length, generated-column mismatch, CHECK) and only reports a lower count. Insert one row per statement. (4)
6. **No `INSERT ... DEFAULT VALUES`** (syntax error). `INSERT INTO t (c) VALUES (DEFAULT)` works (the `DEFAULT` keyword is
   accepted in `VALUES`, but not in `UPDATE ... SET`). (4)
7. **Immutable columns:** primary key, clustered-by (routing) column, partitioned-by columns, generated columns and system
   columns cannot be updated (errors quoted in section 4). Lock them in the grid for existing rows; changing a key is
   delete + insert, not atomic. (3, 4)
8. **Text -> SQL for non-scalar types needs per-type rendering, not `'text'` coercion.** Arrays must be emitted as
   `ARRAY[...]` / `[...]` constructors; `geo_point` display form `(x,y)` is not accepted back; `geo_shape` GeoJSON needs
   `'<json>'::object`. Array *text output* is lossy (embedded `"` and `\` are not escaped), so read arrays for editing as
   JSON via `SELECT {v = col}` or use the extended protocol. Full table in section 4.
9. **Read-after-write:** CrateDB refreshes about once a second. Reads by full-PK equality (or `_id` on PK-less /
   single-column-PK tables) are realtime; everything else is not. Use `RETURNING *` on INSERT/UPDATE to update the grid row,
   drop deleted rows locally, and call `REFRESH TABLE` (7 ms on a 1M-row table) before re-querying a page. (5)
10. **Paging:** always `ORDER BY` the PK (unordered scans are in physical order and a row *moves* after it is updated).
    `LIMIT/OFFSET` on an ordered scan costs 0.5 s at offset 900k of 1M rows; keyset on the PK stays at ~20 ms. Row-value
    comparison `(a,b) > (x,y)` is not supported; expand with `OR`. PK-less tables: `ORDER BY` a user column + `OFFSET`
    (not `_id >`). (5)
11. **Catalog:** use `information_schema` (`schemata`, `tables`, `columns`, `key_column_usage`, `table_partitions`, `views`) and
    `SHOW CREATE TABLE`. System schemas are `information_schema`, `pg_catalog`, `sys`; `blob` holds only blob tables;
    there is no `gc` schema in 6.5.0. (code) `schemas()` for CrateDB currently returns `pg_catalog` as a user schema.
    `psql`-style `\d table` introspection fails. Sub-columns of objects appear as extra `information_schema.columns` rows
    (`obj['a']`) and consume `ordinal_position`. (2)
12. **Cancel and timeouts work:** the PG CancelRequest (`tokio-postgres` `CancelToken`) cancels a running statement within
    milliseconds, error `XX000 "Job killed. Cancellation request by: crate"`, connection stays usable.
    `SET statement_timeout = '30s'` is per session. Cancel is not delivered into `pg_sleep` until the sleep ends. (6)
13. **Errors:** nearly all statement errors are SQLSTATE `XX000`; classify by message text. The server's `DbError`
    message is complete; `Display` of `tokio_postgres::Error` is just "db error" (code) `describe()` already handles this.
    (7)
14. **Row totals:** `SELECT count(*)` is exact and cheap (2-4 ms on 1M rows, unfiltered). Cheap estimate:
    `sum(num_docs)` over `sys.shards` primaries. (5, 7)
15. **No TLS in the stock container** (server answers `N` to SSLRequest); auth is trust by default, password auth sends the
    password in clear text unless SSL is on. (7)

---

## 1. Simple-query protocol behaviour

### 1.1 Multiple statements per message [verified live]

`a; b` in one `Query` message is accepted. Each statement gets its own `RowDescription`/`DataRow`/`CommandComplete`, then
one `ReadyForQuery`:

```
>> select 1; select 2
   RowDesc [('1', 23)]  Row ['1']  Complete 'SELECT 1'
   RowDesc [('2', 23)]  Row ['2']  Complete 'SELECT 1'
   Ready 'I'
>> select 1;;select 2        -> same as above (empty statement skipped)
>> ;                         -> EmptyQueryResponse
```

`tokio-postgres` `simple_query` returns one `CommandComplete(n)` per statement, in order; `batch_execute` throws the counts away.

### 1.2 Transaction statements are no-ops, ROLLBACK does not exist [verified live]

| Statement | Result |
|---|---|
| `begin` | `CommandComplete 'BEGIN'` |
| `start transaction` | `'START 0'` |
| `commit` / `commit work` | `'COMMIT 0'` |
| `end` | `'END 0'` |
| `set session characteristics as transaction isolation level read committed` | `'SET 0'` (server log: "'SET TRANSACTION' statement is ignored. CrateDB doesn't support transactions") |
| `rollback`, `ROLLBACK;` | **ERROR 42601** `line 1:1: extraneous input 'rollback' expecting {<EOF>, 'SELECT', ...}` |
| `savepoint a` | **ERROR 42601** |

`ReadyForQuery` status is always `I` (idle), even after `BEGIN`. An `INSERT` after `BEGIN` is applied at once and is not
undone by anything:

```
begin                                          -> BEGIN
insert into doc.rt_t1 values (1,'a',10)        -> INSERT 0 1
rollback                                       -> ERROR 42601
refresh table doc.rt_t1; select * from doc.rt_t1   -> 1 | a | 10   (row is still there)
```

Docs: CrateDB "doesn't support transactions, which is why clients should generally enable `autocommit`"; `BEGIN`,
`COMMIT` and `START TRANSACTION` "will silently ignore ... all respective parameters" (ROLLBACK is not listed);
`SHOW TRANSACTION ISOLATION LEVEL` returns `read uncommitted`. [docs only] (postgres.html)

### 1.3 `BEGIN; UPDATE ...; COMMIT;` (what the old `run_write` sent) [verified live]

It works when everything succeeds, but it is **not atomic and the wrapper adds nothing**:

```
>> BEGIN; UPDATE doc.rt_t1 SET name='b' WHERE id=1; COMMIT;
   Complete 'BEGIN' | Complete 'UPDATE 1' | Complete 'COMMIT 0' | Ready 'I'
   (tokio-postgres simple_query: CommandComplete(0), CommandComplete(1), CommandComplete(0))

>> BEGIN; UPDATE ... SET name='c' WHERE id=1; UPDATE ... SET nosuchcol='x' WHERE id=1; UPDATE ... SET qty=99 WHERE id=1; COMMIT;
   Complete 'BEGIN' | Complete 'UPDATE 1' | Error 42703 'Column nosuchcol unknown' | Ready 'I'
   -> statements 3 and 4 never ran, statement 1 stays applied (name is now 'c')

>> BEGIN; INSERT INTO doc.rt_t1 (id,name) VALUES (5,'dup'); COMMIT;   (id 5 exists)
   Complete 'BEGIN' | Error 23505 'A document with the same primary key exists already' | Ready 'I'
```

- Execution stops at the first error; earlier statements stay applied; later ones are skipped (including the `COMMIT`).
- The follow-up `ROLLBACK;` that the old code sent on failure is itself a syntax error (ignored by `let _ =`).
- An `UPDATE`/`DELETE` that matches nothing is **not** an error: `BEGIN; UPDATE ... WHERE id=999; COMMIT;` -> `CommandComplete(0)`, `(0)`, `(0)`.
  With `batch_execute` that failure is invisible. Use `simple_query` and read the count of the middle statement.
- `tokio-postgres` `Client::transaction()`: `commit()` succeeds, `rollback()` fails with a db error (42601). Do not use it on CrateDB.

### 1.4 CommandComplete tags seen [verified live]

| Statement | Tag | `tokio-postgres` `CommandComplete(n)` |
|---|---|---|
| `SELECT` | `SELECT <rows>` (also `SELECT 0`) | rows |
| `INSERT` | `INSERT 0 <n>` (`INSERT 0 0` for `ON CONFLICT DO NOTHING` that skipped) | n |
| `UPDATE` | `UPDATE <n>` (no-op value change still counts 1) | n |
| `DELETE` | `DELETE <n>`; `DELETE FROM t` without WHERE -> `DELETE <rows>` | n |
| `DELETE ... WHERE <all rows of a partition>` | **`DELETE -2`** (the partition is dropped, count unknown) | 0 (`-2` fails to parse -> 0). `psql` prints "could not interpret result from server: DELETE -2" |
| `CREATE ...` / `DROP ...` | `CREATE 1`, `DROP 1`, `DROP 0` (IF EXISTS, absent) | 1 / 1 / 0 |
| `ALTER TABLE ...` | `ALTER -2` | 0 |
| `REFRESH TABLE` | `REFRESH 1` | 1 |
| `OPTIMIZE`, `ANALYZE` | `OPTIMIZE 1`, `ANALYZE 1` | 1 |
| `SET` | `SET 0` | 0 |
| `SHOW`, `EXPLAIN` | `SHOW 1`, `EXPLAIN 1` | 1 |
| `KILL '<id>'` | `KILL 0` | 0 |
| `BEGIN` / `COMMIT` | `BEGIN` / `COMMIT 0` | 0 / 0 |

A `SELECT` that returns no rows still sends `RowDescription`, so the column list of an empty table is available from
`SELECT * FROM t LIMIT 0`. [verified live]

### 1.5 Extended protocol also works [verified live]

`client.prepare("insert into doc.rt_t1 (id, name, tags) values ($1, $2, $3)")` -> parameter types `[Int4, Varchar, VarcharArray]`.
A `Vec<String>` bound as `$3` containing `a b`, `c,d`, `q"uote`, `back\slash` was stored and read back (binary format)
byte-exact. `execute()` returns the affected-row count; a duplicate key surfaces as SQLSTATE 23505; binding `&str` to an
int parameter fails client-side ("error serializing parameter 0"). Docs: the extended protocol delays execution until `Sync`
for bulk operations; `COPY` sub-protocol and the function-call sub-protocol are not supported. [docs only] (postgres.html)
This is the lossless route for array/vector editing if the simple-protocol text round trip is too fragile.

### 1.6 A stall after an execution-time error [verified live; explained later, see docs/performance.md]

Found by the research pass: once, in a `tokio-postgres` probe without timeouts, a `select 1; select 2` that followed an error from a
`BEGIN; INSERT (duplicate PK); COMMIT;` batch never completed (killed after 120 s). Replaying that sequence 6 times plus a
750-statement stress loop produced no stall, so it was filed as unexplained.

Later, the integration tests (several connections creating and dropping tables at once) hit it about 1 run in 6 to 10: the
duplicate-key `INSERT` itself never returned. `sys.jobs_log` showed that the server had finished that statement in about 1 ms
with `version conflict, document already exists`, and `sys.jobs` was empty, so the error response was never delivered or never
read. Plain `psql` loops, with or without parallel DDL, could not reproduce it.

Consequences, implemented in `dibi-db`: inserts into tables with a primary key use `ON CONFLICT (pk) DO NOTHING` and read the row
count (0 runs in 40 afterwards), and every write has a 60 s timeout after which the connection is dropped.

---

## 2. Catalog discovery

All queries below ran as written (replace the quoted names). Quote with single quotes; `schema`/`table` here are string
literals (`dibi_db::literal`), not identifiers.

### 2.1 Schemas [verified live]

```sql
SELECT schema_name FROM information_schema.schemata
WHERE schema_name NOT IN ('information_schema', 'pg_catalog', 'sys')
ORDER BY schema_name;
```

Output on this server with one extra user schema: `blob`, `doc`, `rt_s2`.

- System schemas: **`information_schema`, `pg_catalog`, `sys`**. `show schemas` and `pg_namespace` list the same set.
- `blob` is always present; it holds blob tables only (`CREATE BLOB TABLE`) and is user data, not a system schema.
- **`gc` does not exist in 6.5.0**: `select * from gc.dangling_artifacts` -> `Schema 'gc' unknown` (`ALTER CLUSTER GC DANGLING ARTIFACTS` is a statement, not a schema).
- `doc` and `blob` were listed in every run (`doc` always held at least `demo_people`, so "listed when empty" is unverified). A user schema exists only while it has at least one relation: it appeared on `CREATE TABLE rt_s2.rt_other` and vanished from `schemata` when that table was dropped. There is no `CREATE SCHEMA`.
- (code) The current CrateDB query `SELECT DISTINCT table_schema FROM information_schema.tables WHERE table_schema NOT IN ('information_schema','sys')` returns `doc`, **`pg_catalog`**, `rt_s2` (verified): add `pg_catalog`, or use `schemata` as above.

### 2.2 Relations in a schema: tables, views, foreign tables, blob tables [verified live]

```sql
SELECT table_name, table_type, number_of_shards, number_of_replicas,
       clustered_by, partitioned_by
FROM information_schema.tables
WHERE table_schema = 'doc'
ORDER BY table_name;
```

```
 table_name | table_type | number_of_shards | number_of_replicas | clustered_by | partitioned_by
 rt_all     | BASE TABLE |                3 | 0-1                | id           |
 rt_nopk    | BASE TABLE |                4 | 0                  | _id          |
 rt_part    | BASE TABLE |                2 | 0                  | _id          | {"region"}
 rt_t1      | BASE TABLE |                4 | 0                  | id           |
 rt_v       | VIEW       |                  |                    |              |
```

- `table_type` is `BASE TABLE`, `VIEW` or `FOREIGN` (a foreign table created with `CREATE FOREIGN TABLE ... SERVER ...`). [DOCS != LIVE]: docs list only BASE TABLE and VIEW.
- Blob tables show up as `table_schema = 'blob'`, `table_type = 'BASE TABLE'`, `clustered_by = 'digest'`; their only columns are `digest` and `last_modified`; they accept no INSERT/UPDATE/DELETE through SQL and `SHOW CREATE TABLE blob.x` fails ("doesn't support or allow SHOW CREATE operations").
- `number_of_replicas` is **text** (`'0'`, `'0-1'`, `'1'`...). `number_of_shards` is an integer. For a partitioned table these are the defaults for new partitions.
- **Routing column** = `clustered_by`: the column named in `CLUSTERED BY`, else the PK column when the PK has a single column; `_id` otherwise (compound PK without
  explicit CLUSTERED BY, or no PK). Observed: `rt_t1` (PK `id`) -> `id`; `rt_all` (PK `id,tenant`, `CLUSTERED BY (id)`) -> `id`; `rt_part` (PK `id,region`) and `rt_nopk` -> `_id`. Other columns in the row: `closed`, `column_policy`, `routing_hash_function` (`Murmur3`), `version` (object, `version['created']` = `6.5.0`), `settings` (object: `settings['refresh_interval']` = 1000, `settings['translog']...`).
- **Default `column_policy` is `strict`** (new column on INSERT -> `Column x unknown`). [verified live, consistent with docs column-policy.html]
- `SHOW TABLES` (no `IN`) lists the table names of **all non-system schemas** without the schema; do not use it for discovery. `SHOW COLUMNS IN t FROM s` returns columns **alphabetically**, not in table order.

Partitions of a partitioned table:

```sql
SELECT partition_ident, "values" FROM information_schema.table_partitions
WHERE table_schema = 'doc' AND table_name = 'rt_part' ORDER BY partition_ident;
-- partition_ident | values
-- 041mat8         | {"region":"eu"}        (values is an object -> JSON text)
```

`table_partitions` also has `number_of_shards`, `number_of_replicas`, `closed`, `settings` (object), `version`. A partition
appears on the first INSERT with a new partition value and is **dropped automatically** when
`DELETE ... WHERE <partition col> = v` removes the whole partition. [verified live]

View definition (there is no `SHOW CREATE VIEW`; `SHOW CREATE TABLE view` fails):

```sql
SELECT view_definition FROM information_schema.views WHERE table_schema = 'doc' AND table_name = 'rt_v';
-- SELECT "id", "name" FROM "doc"."rt_all"   (multi-line text)   also: is_updatable (always f), owner
```

Views, foreign tables and system tables reject DML: `The relation "doc.rt_v" doesn't support or allow INSERT operations`
(also UPDATE, DELETE, and for `sys.*`). Foreign tables are read-only; `select * from <foreign table>` returned columns in a
different order than declared (`name, id` for a table declared `(id, name)`). [verified live]

### 2.3 Columns with types [verified live]

Top-level columns only (what `SELECT *` returns):

```sql
SELECT column_name, ordinal_position, data_type, is_nullable, column_default,
       is_generated, generation_expression,
       character_maximum_length, numeric_precision, numeric_scale,
       column_details['policy'] AS object_policy
FROM information_schema.columns
WHERE table_schema = 'doc' AND table_name = 'rt_all' AND column_details['path'] = []
ORDER BY ordinal_position;
```

```
 column_name | pos | data_type                | is_nullable | column_default    | is_generated | generation_expression | len | prec | scale | policy
 id          |   1 | integer                  | NO          |                   | NEVER        |                       |     |   32 |     0 | strict
 tenant      |   2 | text                     | NO          |                   | NEVER        |                       |     |      |       | strict
 name        |   3 | text                     | NO          | 'anon'            | NEVER        |                       |     |      |       | strict
 ts          |  10 | timestamp with time zone | YES         | CURRENT_TIMESTAMP | NEVER        |                       |     |      |       | strict
 bits        |  16 | bit                      | YES         |                   | NEVER        |                       |   8 |      |       | strict
 vec         |  17 | float_vector             | YES         |                   | NEVER        |                       |   3 |      |       | strict
 num         |  18 | numeric                  | YES         |                   | NEVER        |                       |     |   10 |     2 | strict
 tags        |  19 | text_array               | YES         |                   | NEVER        |                       |     |      |       | strict
 obj         |  21 | object                   | YES         |                   | NEVER        |                       |     |      |       | dynamic
 strict_obj  |  27 | object                   | YES         |                   | NEVER        |                       |     |      |       | strict
 ign_obj     |  29 | object                   | YES         |                   | NEVER        |                       |     |      |       | ignored
 doubled     |  30 | integer                  | YES         |                   | ALWAYS       | (qty * 2)             |     |   32 |     0 | strict
 vc          |  35 | text                     | YES         |                   | NEVER        |                       |  10 |      |       | strict
```

(rows trimmed; 29 top-level columns in the table.)

- `column_details['path'] = []` selects top-level columns. `column_details` is an object `{name, path, oid, policy}`; for a sub-column `name` is the top-level column and `path` the key path. `column_details['policy']` of an object column is `dynamic` / `strict` / `ignored` (objects with `ignored` accept any keys and are not indexed).
- **Sub-columns appear as separate rows** with the bracket spelling as `column_name`, and they consume `ordinal_position` (so top-level positions are not contiguous: 21, 27, 29, 30 above):

```sql
SELECT column_name, data_type FROM information_schema.columns
WHERE table_schema='doc' AND table_name='rt_all' AND column_details['path'] <> [] ORDER BY ordinal_position;
-- obj['a'] integer | obj['b'] text | obj['nested'] object | obj['nested']['x'] integer | obj['nested']['y'] text | strict_obj['k'] integer
```

  Dynamic objects only list the sub-columns that exist in the schema (those inserted so far); `SELECT obj['nosuch']` on a
  dynamic object returns NULL, on a `strict` object it errors (`Column strict_obj['nosuch'] unknown`).
  The names must not be treated as identifiers: they are `"obj"['a']` in SQL, i.e. quote the column, then subscript.
- **`data_type` strings** seen: `integer`, `bigint`, `smallint`, `real`, `double precision`, `numeric`, `boolean`, `text`,
  `character` (`char(n)`; `character_maximum_length` = n), `text` + `character_maximum_length` for `varchar(n)`, `ip`, `timestamp with time zone`,
  `timestamp without time zone`, `date`, `bit` (length in `character_maximum_length`), `float_vector` (dimensions in
  `character_maximum_length`), `geo_point`, `geo_shape`, `object`, and **arrays as `<element>_array`**: `text_array`,
  `integer_array`, `boolean_array`, `object_array`, nested arrays `integer_array_array`. `udt_name` repeats the same string. There is no
  separate element-type column; the element type is the prefix. `interval` and `time with time zone` cannot be stored in a column
  (`Type ... does not support storage`).
- PK columns report `is_nullable = NO` (and so do `NOT NULL` columns). NOT NULL, PK and CHECK also appear as constraints (2.4).
- `column_default` is SQL text (`'anon'`, `5`, `CURRENT_TIMESTAMP`, `now()`); `is_generated` is `ALWAYS` or `NEVER`;
  `generation_expression` is `(qty * 2)`.
- PostgreSQL-catalog equivalents work for the top-level column list: `pg_catalog.pg_attribute` (`attname, atttypid, attnum, attnotnull, atthasdef`), `pg_class` (`relkind` `r`/`v`/`i`; `relnatts`; `reltuples`). They carry no sub-columns.

### 2.4 Primary key and constraints [verified live]

```sql
SELECT column_name FROM information_schema.key_column_usage
WHERE table_schema = 'doc' AND table_name = 'rt_all'
ORDER BY ordinal_position;
-- id, tenant      (empty for a table without PK, for views and for foreign tables)
```

`key_column_usage` holds only primary-key columns in CrateDB (there are no foreign keys). The join form used by `dibi-db`
(`table_constraints` x `key_column_usage` on `constraint_name`, `table_schema`, `table_name`) also returns `id, tenant`.
Constraint names are `<table>_pkey`; NOT NULL columns appear as `CHECK` constraints named `doc_<table>_<col>_not_null`; user
CHECKs keep their own name (`age_pos`). `information_schema.table_constraints` columns: `constraint_name, constraint_type
(PRIMARY KEY | CHECK), table_schema, table_name, ...`. `pg_catalog.pg_constraint` (`conname, contype 'p', conkey {1,2}`)
and `pg_index` also work.

Columns that cannot be edited on existing rows (see 4.7): PK columns from the query above, plus
`clustered_by` and `partitioned_by` from 2.2, plus `is_generated = 'ALWAYS'`.

### 2.5 Exact DDL: `SHOW CREATE TABLE` [verified live]

```sql
SHOW CREATE TABLE "doc"."rt_all";     -- one row, one column, multi-line text
```

```
CREATE TABLE IF NOT EXISTS "doc"."rt_all" (
   "id" INTEGER NOT NULL,
   "tenant" TEXT NOT NULL,
   "name" TEXT DEFAULT 'anon' NOT NULL,
   "ts" TIMESTAMP WITH TIME ZONE DEFAULT current_timestamp,
   "area" GEO_SHAPE INDEX USING GEOHASH,
   "bits" BIT(8),
   "vec" FLOAT_VECTOR(3),
   "num" NUMERIC(10, 2),
   "tags" ARRAY(TEXT),
   "obj" OBJECT(DYNAMIC) AS (
      "a" INTEGER,
      "nested" OBJECT(DYNAMIC) AS ( "x" INTEGER, "y" TEXT )
   ),
   "strict_obj" OBJECT(STRICT) AS ( "k" INTEGER ),
   "ign_obj" OBJECT(IGNORED),
   "doubled" INTEGER GENERATED ALWAYS AS "qty" * 2,
   "ft" TEXT INDEX USING FULLTEXT WITH ( analyzer = 'english' ),
   "nofield" TEXT INDEX OFF,
   "ch" CHARACTER(3),
   "vc" VARCHAR(10),
   PRIMARY KEY ("id", "tenant")
)
CLUSTERED BY ("id") INTO 3 SHARDS
WITH ( column_policy = 'strict', number_of_replicas = '0-1' )
```

(trimmed.) Partitioned: `CLUSTERED INTO 2 SHARDS` + `PARTITIONED BY ("region")`. CHECK constraints print as
`CONSTRAINT age_pos CHECK("age" >= 0)`. Foreign tables print `CREATE FOREIGN TABLE ... SERVER rt_srv OPTIONS (schema_name 'doc', table_name 'rt_t1')`.
Note the generated expression prints without parentheses (`GENERATED ALWAYS AS "qty" * 2`); `information_schema.columns.generation_expression` has them.
Full-text and `INDEX OFF` definitions are part of the column definition. Views and blob tables do not support `SHOW CREATE`.

### 2.6 `pg_catalog` and psql introspection [verified live]

`pg_catalog` exists with the tables listed in the docs (`pg_class`, `pg_attribute`, `pg_constraint`, `pg_index`, `pg_namespace`, `pg_type`
(trimmed to the types CrateDB uses), `pg_settings`, `pg_stats`, `pg_database`, `pg_roles`, ...). Usable for the basics, but:

- `psql \dn`, `\dt`, `\dv`, `\du` work; **`\d doc.t` and `\dt doc.*` fail** (`mismatched input 'OPERATOR'`, i.e. `OPERATOR(pg_catalog.~)`
  is not supported), `\l` fails (`Column datlocprovider unknown`), `\df` (`pg_get_function_arguments`), `\dT` (`pg_type_is_visible`) fail.
- `pg_class.oid` values are small ints for tables and large negative hashes for pkey "indexes"; `reltuples = -1` until `ANALYZE` has run (7.6).
- `pg_catalog.pg_get_keywords()` exists and returns the reserved-word list (7.1).
- `pg_database` has a single row `crate` regardless of the connection's `dbname`.

---

## 3. Primary key and row identity

### 3.1 Primary key semantics [verified live]

- PK columns are `NOT NULL`: `insert ... (id) values (NULL)` -> `A primary key value must not be NULL`; omitting the PK ->
  ``Column `id` is required but is missing from the insert statement``. No auto-increment / default for PK columns.
- **PK values cannot be updated**: `update t set id = 1000 where id = 1` (also `set id = id`) ->
  `Validation failed for id: Updating a primary key is not supported`. Same for `tenant` of a compound PK and for
  partition columns that are part of the PK. A key change is `DELETE` + `INSERT` (not atomic).
- The same restriction applies to the **clustered-by column** and **partitioned-by columns even without a PK**:
  `Validation failed for a: Updating a clustered-by column is not supported` / `... p: Updating a partitioned-by column is not supported`.
- Compound PK: `WHERE id = 1 AND tenant = 'acme'` -> `UPDATE 1`; `WHERE id = 1` alone is a scan and updates every match (`UPDATE 2` observed).
- Duplicate PK: single-row INSERT -> SQLSTATE `23505` `A document with the same primary key exists already`.

### 3.2 `_id` [verified live]

`_id` is a text system column on every table; `select *` does not include it (select it explicitly).

| Table | `_id` value | Stable? | `WHERE _id = '...'` for UPDATE/DELETE | Realtime (Get) |
|---|---|---|---|---|
| single-column PK (`id int`) | the PK as text: `'1'`, `'400'` | yes | yes | yes (`Get[... DocKeys{'400'}]`) |
| compound PK `(id, tenant)` | opaque base64 of the key tuple: `AgExBGFjbWU=` (= bytes `02 01 '1' 04 'acme'`) | yes | yes | **no** (`Collect`, stale until refresh); use all PK columns instead |
| **no PK** | auto-generated 20-char id: `sWQjqaEBlSin_wm9v1iU` | yes: unchanged by UPDATE | yes | yes (`Get[... DocKeys{'abc'}]`), even for a row not yet refreshed |

Details for the PK-less table:

```sql
insert into doc.rt_nopk (a, b) values (10, 'ten') returning _id, _seq_no, _primary_term, _version;
--  tWQjqaEBlSin_wm97ViY | 1 | 1 | NULL            (RETURNING gives the new _id; _version is NULL there)
select a, b from doc.rt_nopk where _id = 'tWQjqaEBlSin_wm97ViY';      -- 10 | ten   (visible immediately)
select a, b from doc.rt_nopk where a = 10;                            -- 0 rows until the next refresh
update doc.rt_nopk set b = 'ten-upd' where _id = 'tWQjqaEBlSin_wm97ViY';   -- UPDATE 1, same _id afterwards
delete from doc.rt_nopk where _id = 'tWQjqaEBlSin_wm97ViY';                -- DELETE 1
update ... where _id = 'does-not-exist'   -> UPDATE 0       delete ... where _id = 'does-not-exist' -> DELETE 0
```

- Two fully identical rows `(3,'three')` get different `_id`s, and `update ... where a = 3` hit both (`UPDATE 2`): `_id` is the only handle to one of them.
- Docs: `_id` "is a compound string representation of all primary key values of that row. If no primary keys are defined the id is
  randomly generated." [docs only] (system-columns.html) - matches.
- **`_id` supports `=`, `IN (...)`, `<>` and `ORDER BY _id`, but range predicates are broken:** with rows whose `_id`s sort as
  `w2Qy.. < wWQy.. < wmQy.. < xGQy..`, `where _id > 'wWQy..'` and `>=` returned all four rows, `<`/`<=` returned none; on the
  1M-row int-PK table `where _id > '500000'` and `where _id between '2' and '3'` returned the wrong rows (or none). Never
  build keyset paging or ranges on `_id`. [verified live]

### 3.3 Optimistic concurrency columns [verified live]

| Column | Meaning | Use in WHERE |
|---|---|---|
| `_seq_no` | per-shard sequence number of the last write to this row (bumps on every insert/update/delete of that shard's docs) | with `_primary_term`, equality only |
| `_primary_term` | generation of the primary shard (almost always `1` here) | with `_seq_no`, equality only |
| `_version` | per-row counter, +1 per write | works (`UPDATE 0` on mismatch) but **deprecated**: server log `_version system column is deprecated, please use _seq_no and _primary_term instead` |
| `_docid` | Lucene doc id inside a segment | **not stable**: changes on update and segment merge; never use |
| `_score` | relevance (NULL for primary-key Get queries) | n/a |
| `_raw`, `_fetchid` | internal | n/a |

```sql
select _seq_no, _primary_term, _version from doc.rt_t1 where id = 25;           -- 14 | 1 | 2
update doc.rt_t1 set name = 'occ1' where id = 25 and _seq_no = 14 and _primary_term = 1;   -- UPDATE 1 (seq_no is now 15)
update doc.rt_t1 set name = 'x'    where id = 25 and _seq_no = 14 and _primary_term = 1;   -- UPDATE 0 (stale)
update doc.rt_t1 set name = 'x'    where _seq_no = 14 and _primary_term = 1;
--  ERROR: "_seq_no" and "_primary_term" columns can only be used together in the WHERE clause with equals comparisons
--         and if there are also equals comparisons on primary key columns
update doc.rt_t1 set name = 'x' where id = 25 and _seq_no = 15;          -- same ERROR (both columns are required)
delete from doc.rt_t1 where id = 50 and _seq_no = 1  and _primary_term = 1;   -- DELETE 0 (stale)
delete from doc.rt_t1 where id = 50 and _seq_no = 17 and _primary_term = 1;   -- DELETE 1
-- PK-less table: works with _id as the identity
update doc.rt_nopk set b = 'x' where _id = 'sWQj...' and _seq_no = 1 and _primary_term = 1;   -- UPDATE 1 (or 0 if stale)
-- compound PK: all PK columns are needed; id = 2 alone -> the ERROR above
update doc.rt_all set name='x' where id = 2 and tenant = 'acme' and _seq_no = 999 and _primary_term = 1;   -- UPDATE 0
```

- **The next token comes back in RETURNING:** `update ... where id = 960 returning id, name, _seq_no, _primary_term` -> `54 | 1`, and a
  later `select _seq_no` returned the same `54`; `insert ... returning _seq_no` -> `53`, equal to the following select. `_version` is NULL in
  RETURNING.
- [DOCS != LIVE, minor] occ.html says seq_no/primary_term "can only be used when specifying the whole primary key"; live also accepts `_id` on tables without PK.
- Other statement-level guards do not give OCC (see 5.3).

### 3.4 Recommended identity strategy

1. PK present: key = all PK columns (equality). Hidden columns: `_seq_no`, `_primary_term`.
2. No PK: key = `_id` (hidden column), plus `_seq_no`/`_primary_term` for the guard.
3. Compose `WHERE <identity> [AND "_seq_no" = n AND "_primary_term" = t]`. `n == 0` rows -> "changed or deleted by someone else".

---

## 4. Write semantics

### 4.1 INSERT [verified live]

```sql
insert into doc.rt_t1 (id, name, qty) values (300, DEFAULT, DEFAULT);        -- INSERT 0 1  (DEFAULT keyword works in VALUES)
insert into doc.rt_t1 default values;                                         -- ERROR 42601: extraneous input 'default' expecting {'SELECT','WITH','VALUES','('}
insert into doc.rt_nopk (a) values (DEFAULT);                                 -- INSERT 0 1 (column default / NULL; the way to add an "empty" row)
insert into doc.rt_t1 (id, name) values (301,'a'), (302,'b'), (303,'c');     -- INSERT 0 3
insert into doc.rt_t1 (id, name) select x, 'sel' from generate_series(650,652) as g(x);   -- INSERT 0 3
```

The empty-row case: PK tables need the PK column(s); PK-less tables need at least one column listed.

`ON CONFLICT`:

```sql
... values (301,'dup')     on conflict (id) do nothing;                        -- INSERT 0 0
... values (301,'upsert')  on conflict (id) do update set name = excluded.name; -- INSERT 0 1
... values (301,'u2', 5)   on conflict (id) do update set name = excluded.name, qty = excluded.qty + 1;   -- INSERT 0 1
... values (301,'x')       on conflict do nothing;                             -- accepted without target
... values (301,'x')       on duplicate key update name = values(name);        -- ERROR 42601 (MySQL form unsupported)
```

`ON CONFLICT` requires a PK to do anything useful (docs: needs a primary key) [docs only].

`RETURNING`:

| Statement | RETURNING |
|---|---|
| `INSERT ... RETURNING id, name, _id, _seq_no` | works (`_version` is NULL); multi-row returns rows in **server order, not input order** (312 before 311) |
| `UPDATE ... RETURNING id, name, _seq_no` | works, returns post-update values; 0 rows when nothing matched |
| `DELETE ... RETURNING` | **syntax error** (`mismatched input 'returning' expecting {<EOF>, ';'}`); remove the row locally |
| `INSERT ... ON CONFLICT DO UPDATE ... RETURNING` | works |

Rows-affected tags are in 1.4. A multi-row INSERT reports the count of rows that succeeded.

#### The multi-row INSERT trap [verified live; DOCS != LIVE]

Execution-time failures inside a multi-row `VALUES` list do **not** raise an error; the failing rows are skipped and the tag shows
the smaller count (`id 600` already existed):

| Statement | Result | What was stored |
|---|---|---|
| `values (601,'a'),(600,'dup'),(602,'c')` | `INSERT 0 2`, no error | 601, 602 (600 unchanged) |
| `(id, vc) values (610,'ok'),(611,'0123456789ABC'),(612,'ok2')` (varchar(10)) | `INSERT 0 2` | 610, 612 |
| `(id, nn) values (620,'a'),(621,NULL),(622,'c')` (NOT NULL) | `INSERT 0 2` | 620, 622 |
| `(id, qty, doubled) values (630,1,2),(631,1,99),(632,2,4)` | `INSERT 0 2` | 630, 632 |
| `values (315,'x'),(315,'y')` (dup inside the statement) | `INSERT 0 1` | first one |
| `insert ... select 600,'x' from generate_series(1,1)` | `INSERT 0 0`, no error | nothing |
| `(id,num) values (640,1.5),(641,123456789012),(642,2.5)` | **ERROR** (`Cannot cast ... to numeric(10,2)`) | nothing (analysis-time error) |
| single row `values (600,'dup-single')` | **ERROR 23505** | nothing |

Rule: *analysis-time* errors (unknown column, cast failure, syntax) fail the whole statement; *runtime* errors (duplicate PK,
NOT NULL, CHECK, length, generated-column mismatch) skip rows silently. `dml.rst` says "if there are any issues an error message is
returned and no row is inserted"; the HTTP docs describe the same runtime errors as per-argument `rowcount: -2` for bulk requests
(http.html#bulk-errors). Over the PG wire the information is lost. **Insert one row per statement** (also what the grid needs for per-row error
reporting), or compare the count with the rows sent.

### 4.2 UPDATE [verified live]

```sql
update doc.rt_t1 set name = 'beta', qty = '11' where id = 1;          -- UPDATE 1 (text '11' cast to int)
update doc.rt_t1 set name = NULL where id = 1;                        -- UPDATE 1
update doc.rt_t1 set name = 'a'  where id = 1;                        -- UPDATE 1 even when the value is unchanged
update doc.rt_t1 set qty = 1 where id = 99999;                        -- UPDATE 0 (no error)
update doc.rt_t1 set qty = 1 where qty > 0;                           -- UPDATE <n>, search-based
update doc.rt_t1 set nn = DEFAULT where id = 1;                       -- ERROR 42601: DEFAULT is not valid in SET
update doc.rt_t1 set nn = NULL where id = 1;                          -- ERROR: "nn" must not be null
```

Object columns:

```sql
update doc.rt_t1 set obj = '{"a":5,"b":"q"}' where id = 1;            -- replaces the whole object (other keys vanish)
update doc.rt_t1 set obj['a'] = 7 where id = 1;                       -- merges one key (UPDATE 1)
update doc.rt_t1 set obj['a'] = '8' where id = 1;                     -- text cast to the sub-column type
update doc.rt_t1 set obj['nested']['x'] = 9 where id = 1;
update doc.rt_t1 set obj['nosuch'] = 1 where id = 1;                  -- dynamic object: adds the key (UPDATE 1)
update doc.rt_t1 set strict_obj['zz'] = 3 where id = 1;               -- ERROR: Column strict_obj['zz'] unknown
update doc.rt_t1 set ign_obj['whatever'] = 3 where id = 1;            -- OK (ignored objects take anything)
update doc.rt_t1 set obj = NULL where id = 1;                         -- UPDATE 1
```

Read-back after `insert ... (id, obj) values (119, '{"a":1.7}')`: stored `{"a":1}` (the float is **silently truncated** for an int sub-column);
`'{"a":"notint"}'` errors (`Cannot cast object element a with value notint to type integer`).

Non-editable targets [verified live]:

| Target | Error |
|---|---|
| PK column | `Validation failed for id: Updating a primary key is not supported` |
| clustered-by column (no PK) | `Validation failed for a: Updating a clustered-by column is not supported` |
| partitioned-by column | `Validation failed for p: Updating a partitioned-by column is not supported` |
| `_id` | `Validation failed for _id: Updating a system column is not supported` |
| generated column | `Given value 5 for generated column doubled does not match calculation (qty * 2) = 22` (only accepted when it equals the computed value; treat as read-only) |
| view / foreign / `sys.*` | `The relation "doc.rt_v" doesn't support or allow UPDATE operations` |

### 4.3 DELETE [verified live]

`DELETE FROM t WHERE <full PK>` -> `DELETE 1`/`0`; `DELETE FROM t` -> `DELETE <rows>` (all rows; docs: "the effect is to delete all rows in the table");
`DELETE ... WHERE _id = '...'` on PK-less tables works; no `RETURNING`; no `EXPLAIN` for DML
(`EXPLAIN is not supported for Update{...}`).

### 4.4 Literal formats from text, and what reading returns

Everything below was inserted/updated through the simple protocol and read back as text. "Accepted" means a plain quoted string
literal (`'...'`) assigned to a column of that type in `VALUES` or `SET`. The "Output" column is exactly what `simple_query` returns
(the cell text), with the OID from `RowDescription`.

| Type (`data_type`) | OID | Output text | Accepted as `'text'` | Rejected / notes |
|---|---|---|---|---|
| boolean | 16 | `t` / `f` | `'true'`, `'t'`, `'yes'`, `'1'`, `'f'`, `'0'` | `'maybe'` -> cast error |
| smallint / integer / bigint | 21 / 23 / 20 | digits | `'12'`, `'-32768'` | `''`, `'abc'`, out of range -> `Cannot cast`. **bigint cannot hold `9223372036854775807` or `-9223372036854775808`**: `Value 9223372036854775807 exceeds allowed range for column of type bigint` (also in `big + 1`); `...806` is fine |
| real / double precision | 700 / 701 | Java style: `1.0E10`, `1.0E300`, `0.3333333`, `NaN`, `Infinity` | `'1.5'`, `'1.0E10'`, `'NaN'`, `'Infinity'`, `'1e10'` | |
| numeric(p,s) | 1700 | `12345.67`, padded `1000.00` | `'12345.67'`, `'1e3'`; extra scale is **rounded** (`'12345.678'` -> `12345.68`) | precision overflow -> `Cannot cast ... to numeric(10,2)` |
| text / varchar(n) | 1043 | as is | anything; `''` is a value distinct from NULL | `varchar(10)` longer -> `'...' is too long for the text type of length: 10` |
| char(n) | 1042 | **blank-padded**: `a  ` | `'a'` | longer than n -> error |
| ip | 1043 (text) | `192.168.0.1`, `::1` | those | `'notip'` -> cast error |
| timestamp with time zone | 1184 | `2024-05-06 12:53:20.000+00` (always UTC `+00`, millisecond precision) | ISO `'2024-05-06T07:08:09.123Z'`, `'2024-05-06 07:08:09+02'` (stored as 05:08:09 UTC), `'2024-05-06'`, epoch ms as number or digit string `'1715000000000'`, and the output form itself | `'2024-05-06 07:08:09 Europe/Berlin'`, `'garbage'`; microseconds are cut to ms; year `0001-01-01` OK |
| timestamp without time zone | 1114 | `2024-05-06 07:08:09.123` | `'2024-05-06 07:08:09'`, with offset `'...+02:00'` (**offset ignored**, wall clock kept) | |
| date | 1082 | `2024-05-06` | `'2024-05-06'`, epoch ms `1715000000000` | `'2024-02-30'` -> cast error |
| bit(n) | 1560 | `10101010` | `'10101010'`, `B'10101010'` | wrong length -> `bit string length 4 does not match type bit(8)`; non-0/1 -> cast error |
| **geo_point** | 600 (PG `point`) | **`(10.5,20.5)`** = (lon,lat) | **`'[10.5, 20.5]'`** (JSON-array string), `'POINT (10.5 20.5)'` (WKT), or unquoted `[10.5, 20.5]` | **the output form `'(10.5,20.5)'` is rejected** (`Cannot cast ... to geo_point`), as are `'10.5, 20.5'` and GeoJSON text. Convert `(x,y)` -> `'POINT (x y)'` |
| **geo_shape** | 114 (json) | GeoJSON, e.g. `{"coordinates":[[[0.0,0.0],[0.0,1.0],...]],"type":"Polygon"}` | WKT string `'POLYGON ((0 0, 1 0, 1 1, 0 1, 0 0))'`; GeoJSON only as `'<json>'::object` | plain `'{"type":"Polygon",...}'` and `'...'::geo_shape` -> `Cannot cast ... to geo_shape` |
| **float_vector(n)** | 1021 (`float4[]`) | **`{"1.5","2.5","3.5"}`** (elements quoted) | `'{1.5,2.5,3.5}'`, the quoted output form `'{"1.0","2.0","3.0"}'`, unquoted `[1.0,2.0,3.0]` | `'[1.0, 2.0, 3.0]'` as string -> cast error; wrong length -> `The number of vector dimensions does not match the field type` |
| object | 114 (json) | JSON, **key order not preserved**: `{"a":1,"nested":{"x":5,"y":"z"},"b":"x"}` | JSON string `'{"a":1,"b":"x"}'`, `'{}'`, `'{"a":null}'`, unquoted `{a=1, b='x'}`, `'<json>'::object` | `'{a=1, b=x}'` (as string) -> error; `'not json'` -> `Cannot cast value not json to type object`; `'[]'` is accepted and becomes `{}`; strict object + unknown key -> `Cannot add column zz to strict object strict_obj`; wrong sub-type -> cast error; float into int sub-column silently truncated |
| array of scalars | 1015 `_varchar`, 1007 `_int4`, 1016 `_int8`, ... | **`{"a","b","c"}`**, numbers quoted too `{"1","2","3"}`, NULL element unquoted `NULL`, empty `{}`, NULL array is SQL NULL | **constructors only**: `ARRAY['a','b']`, `['a','b']`, `[]`, `NULL` | see 4.5 |
| array of objects | 199 (`_json`) | `{"{\"t\":\"a\\\"b\",\"k\":1}","{\"t\":\"c,d\",\"k\":2}"}` (each element a JSON string, escaped) | `[{k=1, t='a'}, {k=2, t='b'}]`, `ARRAY['{"k":3}'::object]` | `'[{"k":1}]'` and `'{"{...}"}'` strings -> cast error |
| nested array `array(array(int))` | 114 (json) | JSON text: `[[1,2],[3]]` | `[[1,2],[3]]` | (docs: multidimensional arrays are streamed as JSON) |
| time with time zone, interval | | | | cannot be column types |

### 4.5 Arrays from text are the sharp edge [verified live; DOCS != LIVE]

*Output* (lossy): every element is wrapped in `"`, but `"` and `\` **inside** an element are not escaped, so the text is ambiguous:

```
insert ... tags = ARRAY['x y','c,d','q"uote','back\slash', NULL, '']
simple_query text -> {"x y","c,d","q"uote","back\slash",NULL,""}
                     (the same string as for an array with elements  x y | c,d | q | uote | ...)
```

*Input* from a string literal is parsed as a comma-separated list of **SQL expressions** inside braces, not as PG array syntax:

| Literal | text[] | int[] |
|---|---|---|
| `'{1,2,3}'` | n/a | OK |
| `'{"4","5"}'` | n/a | OK |
| `'{a,b}'` | **ERROR** `Column a unknown` | n/a |
| `'{"a","b"}'` (PG style, = the output form) | **ERROR** `Columns cannot be used in this context. Maybe you wanted to use a string literal which requires single quotes: 'a'` | n/a |
| `'{''a'',''b''}'` | OK | n/a |
| `'{''it''''s''}'`, `'{NULL}'`, `'{null,''a''}'` | OK | n/a |
| `'["a","b"]'`, `'[1,2,3]'` | **ERROR** `Cannot convert VALUES element ... of type text to text_array` | same |
| `'{}'` | **ERROR** | |
| `'{''x'',''y,z'',''q"r'',''b\\s''}'` | **ERROR** | |
| `cast('{a,b}' as text[])`, `'{a,b}'::array(text)` | **ERROR** `Column a unknown` | `'{1,2}'::int[]` OK |
| `ARRAY['a','b']`, `['a','b']`, `[]`, `ARRAY['x y','c,d','q"uote','back\slash',NULL,'']` | OK, lossless | OK |

The docs promise `SELECT '{ab, CD, "CD", null, "null"}'::ARRAY(TEXT)` works [docs only: data-types.html]. **[DOCS != LIVE]**: on 6.5.0 that
*literal* fails with `Column ab unknown`; the same cast on a *bound parameter* (`cast($1 as array(text))`, tried once through the HTTP endpoint only to
compare) returns `["ab","CD","CD",null,"null"]`. Constant folding of literal casts goes through a different, expression-based path.

Consequences for the grid:

- Render an array cell value from the user's text via a **parser for the output format -> `ARRAY[...]`**, never assign the display
  string back. Elements must be emitted with `dibi_db::literal`. Because the output format is ambiguous, prefer an editor that
  gets exact data: select the column as JSON with the object wrapper,

  ```sql
  select {v = tags} from doc.rt_t1 where id = 51;
  -- {"v":["x y","c,d","q\"uote","back\\slash",null,""]}      lossless JSON
  select {v = loc} ...   -- {"v":[10.5,20.5]}   (geo_point as [lon,lat], accepted back as '[10.5, 20.5]')
  select {v = vec} ...   -- {"v":[1.0,2.0,3.0]}
  select {v = area} ...  -- {"v":{"coordinates":[[...]],"type":"Polygon"}}   (-> write back as '<json>'::object)
  ```

  or use the extended protocol with typed binds (1.5), which round-trips text[] exactly.
- `unnest(tags)` and subscript `tags[1]` also work; `cast(arr as text)`, `arr::json` and `to_json` do not exist (`Cannot cast expressions from type text_array to type text`).
- `cast(ts as text)` returns **epoch milliseconds**, not the display string.

### 4.6 Text round trip summary for a cell editor

| Column type | Edit text shown | SQL to write |
|---|---|---|
| scalars (int, real, numeric, text, ip, bit, date, timestamp[tz], bool) | the output text | `literal(text)` (display text is accepted back, incl. `12345.67`, `1.0E10`, `2024-05-06 12:53:20.000+00`, `t`/`f`, `10101010`) |
| NULL vs empty string | distinct | `NULL` vs `''` (text); `''` is invalid for numbers/dates |
| object / ignored object | JSON text | `literal(json)` (or `literal(json) || '::object'` form); sub-field edit `col['a'] = literal` |
| float_vector | `{"1.0","2.0"}` is accepted as is | `literal(text)` |
| geo_point | `(x,y)` | `literal('POINT (x y)')` |
| geo_shape | GeoJSON | `literal(json)::object` |
| array | parse `{...}` or, better, fetch `{v=col}` JSON | `ARRAY[lit, lit, ...]` or `[]` or `NULL` |
| nested array | JSON `[[1,2],[3]]` | `[[1,2],[3]]` (unquoted expression) |
| array of objects | parse `{"{...}"}` (JSON per element) | `[{k=1,t='a'}]` or `ARRAY['{...}'::object, ...]` |
| generated, PK (existing rows), clustered-by, partitioned-by, `_id` | read-only | n/a |

### 4.7 Column types/roles that cannot be edited [verified live]

Generated columns (`is_generated = 'ALWAYS'`), system columns, primary-key columns, the clustered-by column, partition columns,
columns of views/foreign/system tables. Insert-time exceptions: PK and clustered-by/partition columns are of course supplied on
INSERT. A generated column can be omitted on INSERT (it is computed) and can be added by `ALTER TABLE ADD COLUMN ... GENERATED ALWAYS AS`
only when the table is empty (`Cannot add a generated column to a table that isn't empty`).

---

## 5. Consistency, performance and paging

### 5.1 Refresh and read-your-writes [verified live; docs agree]

Writes become visible to search queries after the next refresh. Default `refresh_interval` is 1000 ms
(`information_schema.tables.settings['refresh_interval']` = 1000); docs: the default refresh runs only while the table is
not idle (no query for 30 s) and a query that touches an idle table triggers a refresh; setting `refresh_interval`
explicitly refreshes regardless of idleness. [docs only] (create-table.html)

Observed on one connection, no sleeps (`rt_t1`, PK `id`):

| Step | Result |
|---|---|
| `insert (200,'ryw')` | `INSERT 0 1` |
| `select ... where id = 200` | **1 row** (Get, realtime) |
| `select ... where id in (200, 201)` | 1 row (Get) |
| `select ... where _id = '200'` | 1 row |
| `select ... where name = 'ryw'` | **0 rows** |
| `select count(*) ... where id >= 200` | 0 |
| `update ... set qty = 2 where id = 200` | `UPDATE 1`; `select ... where id = 200` shows 2 |
| `update ... set qty = 3 where name = 'ryw'` | **`UPDATE 0`** (row invisible to the search) |
| `delete ... where id = 202` right after insert | `DELETE 1` |
| `delete ... where name = 'delnp'` right after insert | **`DELETE 0`**, row survives and shows up after refresh |
| after `sleep 1.2 s` | `where name in ('ryw','ryw2')` returns both rows, updates by name work |
| `insert ...; refresh table doc.rt_t1; select ...` in one string | `INSERT 0 1`, `REFRESH 1`, 1 row |

A search-based `UPDATE`/`DELETE` also acts on the **last refreshed snapshot**: `update t set n=1 where id=2 and n=5` (primary key plus another
predicate) is not a primary-key lookup. Right after an insert it returns `UPDATE 0`; after `refresh` and a first update (not yet
refreshed) a second `where id = 1 and name = 'a'` still returned `UPDATE 1` although `name` was already `a2`, and overwrote it. Value guards in WHERE are
therefore unsafe inside the refresh window; use `_seq_no`/`_primary_term` (3.3).

Which reads are realtime (plan shows `Get[... DocKeys{...}]`): equality on **all** PK columns (also with `IN`, `OR` of such equalities, a
quoted literal for an int PK, extra filters in a SELECT); `_id = '...'` on single-column-PK and PK-less tables. Not realtime
(`Collect[...]`): partial compound-PK equality, `between`, `>`, non-PK predicates, compound-PK `_id = ...`, long `IN` lists
(docs: when "lots of values" are tested, `Collect` may replace `Get`). `EXPLAIN select ...` tells; `EXPLAIN` of DML is unsupported. [docs agree: refresh.html, storage-consistency.html]

### 5.2 Recommended GUI pattern

1. After an INSERT/UPDATE use `RETURNING *` (or select by full PK / `_id`, which is realtime) to repaint the row. For a delete, drop the row locally.
2. Before re-querying a page, send `REFRESH TABLE "s"."t"` (cost on 1M rows after a one-row change: **7 ms**; `refresh_interval` stays at the default).
   In one message: `UPDATE ...; REFRESH TABLE "s"."t"` works (verified with `INSERT; REFRESH; SELECT`).
3. Never gate an edit on values read from a non-PK search without refreshing first.
4. Per-table `ALTER TABLE t SET (refresh_interval = 0)` disables the periodic refresh (writes then need `REFRESH`); `ALTER TABLE t RESET (refresh_interval)` restores the default. A global change is unnecessary for a GUI.

### 5.3 Row order and paging cost (1,000,000-row table, 4 shards, PK `id int`; `SELECT *` pages of 100, warm) [verified live]

| Query | Time |
|---|---|
| `select * from t limit 100 offset 0 / 10000 / 900000` (no ORDER BY) | 10 ms / 5 ms / 27 ms |
| `... order by id limit 100 offset 0 / 10000 / 100000 / 500000 / 900000` | 141 ms (cold) / 51 ms / 160 ms / **507 ms / 506 ms** |
| `... order by v` (non-PK text) `offset 100000 / 900000` | 258 ms / **1051 ms** |
| `... order by id limit 100 offset 1000000000` (beyond end) | 1.18 s, 0 rows |
| keyset `where id > 0/1000/100000/500000/900000 order by id limit 100` | 35 / 36 / 23 / 18 / 20 ms |
| keyset desc `where id < 500000 order by id desc limit 100` | 67 ms |
| `select count(*) from t` | **2-4 ms** (exact) |
| `select count(*) from t where grp = 5` | 12 ms (10,000) |
| `select sum(num_docs) from sys.shards where schema_name='doc' and table_name='t' and "primary"` | 3-8 ms |
| `select * from t limit 9223372036854775807` (all rows) | 7.3 s for 1M rows |

- **Unordered scans are not stable.** Without `ORDER BY` the order is physical (per shard, then segment). After `UPDATE` of the first row of a 69-row
  table the row moved from position 1 to position 17 in the next unordered scan. Page queries must order by the PK (dibi-db's `page()` now takes `order_by`).
- Keyset on a single-column PK: `... WHERE "id" > <last> ORDER BY "id" LIMIT n`. Compound PK: row-value comparison is a syntax error, expand:
  `WHERE "a" > x OR ("a" = x AND "b" > y) ORDER BY "a","b" LIMIT n` (works, plan `Collect ... OrderBy`). Previous page: reverse the comparison and `ORDER BY ... DESC`.
- PK-less tables: no usable keyset column unless the user picks one; `ORDER BY` a user column + `OFFSET`. `ORDER BY _id` sorts (text order) but `_id >` is broken (3.2).
- `LIMIT n OFFSET m`, `OFFSET m` alone, `LIMIT ALL OFFSET m`, `FETCH FIRST n ROWS ONLY` are accepted; `LIMIT -1`, `OFFSET -1` and MySQL `LIMIT m, n` are syntax errors.
- Defaults: **no row cap on the simple protocol** (1M rows came back in 4.3 s, 5M in 22.5 s in a Python reader). There is no `max_row_count` setting:
  `SHOW max_row_count` -> `Unknown session setting name`, and `SET max_row_count = 3` (and `SET foo = 1`) is **silently accepted and ignored**.
  Unknown `SET` names are swallowed, so a typo in a setting does nothing. Bound result size on the client (`ROW_CAP`) or with `LIMIT`. Docs: JDBC `setFetchSize` uses the extended protocol with portal suspension. [docs only]
- Session settings that exist (`SHOW ALL`): `application_name`, `client_encoding`, `datestyle`, `enable_hashjoin`, `error_on_unknown_object_key`, `insert_select_fail_fast`,
  `max_identifier_length` (255), `max_index_keys`, `memory.operation_limit`, `search_path`, `server_version` (15.0), `server_version_num`, `standard_conforming_strings`,
  `statement_timeout`, many `optimizer_*` flags.

---

## 6. Query cancel and timeouts

### 6.1 Cancel request and KILL [verified live]

- `BackendKeyData` is sent at startup (`pid=177 key=253901891` in one run). A standard `CancelRequest` (new connection, `80877102`, pid, key) is accepted; the server closes
  that connection without reply, as PostgreSQL does.
- Against a CPU-bound query (`select count(*) from generate_series(1,200000) a(x), generate_series(1,200000) b(y) where x+y = 123456789012`) the cancel took effect immediately:

```
Error XX000 "Job killed. Cancellation request by: crate"     ReadyForQuery 'I'     (same connection then ran `select 1`)
```

  With `tokio-postgres`: `client.cancel_token().cancel_query(NoTls)` after 1.5 s -> `Ok(())`; the pending `simple_query` returned `Err` 1.50 s after start with that message,
  code `SQLSTATE XX000`; the connection stayed usable. So `dibi_db::cancel` works unchanged. Detect cancellation by the message prefix `Job killed.`
  (there is no `57014 query_canceled`).
- `KILL '<job_id>'` from another session: `SELECT id, stmt FROM sys.jobs WHERE stmt LIKE '%...%'` then `KILL '<uuid>'` -> `KILL 0`; the victim got
  `Job killed. KILL invoked by user: crate`. `sys.jobs` holds only running jobs (client's own `select ... from sys.jobs` shows itself). `KILL ALL` kills all jobs of the
  current user (docs) and was deliberately not run on this shared server. `KILL` with a non-UUID -> `Can not parse job ID: 'zzzz'`. SQL comments are stripped from `sys.jobs.stmt`
  (match on a distinctive constant instead of a `/* tag */`).
- **`pg_sleep` is not interruptible**: with `select pg_sleep(20.11)` both cancel and KILL were accepted but the error was delivered only when the sleep ended (20.12 s), after a
  `RowDescription` and a NULL `DataRow`. Don't use `pg_sleep` to test cancellation.
- `sys.jobs_log` keeps finished statements (1,932 rows seen; size is bounded by a `stats.jobs_log_size` setting [docs only]). `sys.sessions` lists connections
  (`id, auth_user, session_user, client_address, protocol, ssl, last_statement, last_job_id, time_created, settings`). [verified live]

### 6.2 Statement timeout [verified live]

```sql
SET statement_timeout = '2s';        -- also: SET statement_timeout = 1500 (milliseconds -> '1.5s'), SET SESSION ..., SET statement_timeout TO 0
SHOW statement_timeout;              -- 2s
select <heavy>;                      -- ERROR XX000 "Job killed. statement_timeout (2s/exec)" after 2.01 s; connection stays usable
SET statement_timeout = 0;           -- disable (default is 0 = off)
RESET statement_timeout;             -- ERROR 42601 (RESET is only valid for GLOBAL settings); use SET ... = 0
```

Docs: the value is an interval in milliseconds, max 2147483647 ms (about 24 days). [docs only] (config/session.html) A per-session
timeout is the right tool for the grid's own page queries; keep user-authored queries on their own connection/cancel token.

---

## 7. Dialect gotchas

### 7.1 Identifiers, quoting, reserved words [verified live]

- Unquoted identifiers are folded to **lower case**; `"quoted"` keeps case. `select * from doc.rt_case` fails for a table created as `"rt_Case"` with
  `Relation 'doc.rt_case' unknown. Maybe you meant one of: "rt_Case", "rt_Case3"`. Column `"MixedCol"` must always be quoted.
  Always use `dibi_db::quote_ident` (doubles `"`). A column named `a"q` works.
- Not allowed in **column** names: `.` (`"a.b" contains a dot`), `[` `]` (`conflicts with subscript pattern`), whitespace characters other than space (newline rejected, a plain space is fine), and names that clash with
  system columns (`"_id"` -> `conflicts with system column`). `_under` (leading underscore) was accepted. `max_identifier_length` = 255 bytes. Unicode (`ünï`) works.
  Unquoted `A` and `a` fold to the same name and are rejected as duplicates (`column "a" specified more than once`); whether quoted `"a"` and `"A"` may coexist was not verified.
- Reserved words that must be quoted (from `pg_catalog.pg_get_keywords() where catcode = 'R'`, 96 words on 6.5.0):
  `add all alter and any array as asc between by called case cast column constraint costs create cross current_catalog current_date current_role current_time current_timestamp current_user default delete deny desc describe directory distinct drop else end escape except exists extract false first for from full function grant group having if in index inner input insert intersect into is join last left like limit match natural not null nulls object offset on or order outer persistent recursive reset returns revoke right select session_user set some stratify table then transient true try_cast unbounded union update user using when where with`.
  `key` and `value` are *not* reserved. Quoted `"order"`, `"select"`, `"user"`, `"group"`, `"table"`, `"with space"` worked in DDL, INSERT, SELECT, UPDATE, ORDER BY. Because the set changes between versions, quote every identifier unconditionally (already the rule in dibi-db).
- String literals: `'it''s'`; `E'a\nb'` escape strings work; `standard_conforming_strings = on` so `'back\slash'` is literal; dollar quoting `$$...$$` works; `'a' || NULL` is NULL but `concat('a', NULL)` is `a`.
  `current_timestamp`, `now()` work; `localtimestamp` and `SHOW timezone` do not exist; `SET TIME ZONE 'Europe/Berlin'` is accepted but wire timestamps stay in UTC (`+00`).

### 7.2 Row counts and totals [verified live]

- `SELECT count(*)` is exact; without `WHERE` it answers from shard metadata (2-4 ms for 1M rows). It reflects the last refresh (a row inserted <1 s ago is not counted).
- Cheap estimate that does not depend on a scan: `SELECT sum(num_docs) FROM sys.shards WHERE schema_name='doc' AND table_name='t' AND "primary"` (3-8 ms; same refresh visibility;
  includes all partitions; `num_docs` does not drop after a delete until the next refresh). After `ANALYZE`, `pg_class.reltuples` is populated (1000000.0; it is `-1.0` before).
- Table size: `sum(size)` over the same `sys.shards` rows (bytes).

### 7.3 EXPLAIN [verified live]

`EXPLAIN select ...` returns one `QUERY PLAN` cell with a multi-line tree (`Fetch/Limit/OrderBy/Collect[doc.t | [cols] | (filter)] (rows=unknown)`); `Get[...]` marks a
primary-key lookup. `EXPLAIN ANALYZE` returns a JSON string; `EXPLAIN (COSTS FALSE)`, `EXPLAIN VERBOSE` work; `EXPLAIN (FORMAT JSON)` does not; `EXPLAIN UPDATE|DELETE|INSERT` -> `EXPLAIN is not supported for ...`.

### 7.4 Version, schema, identity [verified live]

```
select version()               -> CrateDB 6.5.0 (built 1389abd/NA, Linux 6.18.44-fc-v236 amd64, OpenJDK 64-Bit Server VM 26.0.2.1+1)
show server_version            -> 15.0              (server_version_num 150000)
startup ParameterStatus        -> crate_version=6.5.0, server_version=15.0, server_encoding=UTF8, client_encoding=UTF8, datestyle=ISO,
                                  TimeZone=UTC, integer_datetimes=on, standard_conforming_strings=on
select current_schema(), current_schemas(true), current_user, current_database()
                               -> doc | {"pg_catalog","doc"} | crate | crate
```

- Detect CrateDB with `select version()` starting with `CrateDB `. `tokio-postgres` does not expose `ParameterStatus`, so `crate_version` is unreachable; `show crate_version` fails.
  `sys.nodes` has `version['number']`.
- `current_database()` is always `crate`. **The startup `database` parameter becomes the default schema** (search_path): `dbname=doc` -> `doc`,
  `dbname=crate` -> `crate` (then `select * from rt_t1` -> `Relation 'rt_t1' unknown`), `dbname=rt_s2` -> `rt_s2`, `dbname=nonexistent` -> `nonexistent`, empty -> `doc`,
  `dbname=doc,rt_s2` -> search_path `doc,rt_s2`. [docs agree: "the `database` parameter sets the default schema name"] `SET search_path = rt_s2, doc` changes it at runtime.
- [DOCS != LIVE, minor] postgres.html says in one paragraph that ParameterStatus `server_version` "emulates PostgreSQL 9.5"; another section and the live server say 15.

### 7.5 Authentication and TLS [verified live + docs]

- Startup: `AuthenticationOk` immediately for user `crate` (no password) - HBA effectively off in this container. Unknown user -> `FATAL 28000 trust authentication failed for user "someoneelse"` (user management is active: the user must exist, `sys.users` has `crate` only). [verified live]
- `SSLRequest` is answered with `N` (no SSL); `psql sslmode=require` -> "server does not support SSL, but SSL was required"; `GSSENCRequest` -> `E`. [verified live]
  SSL is enabled per protocol with `ssl.psql.enabled: true` plus a keystore in `crate.yml`; clients then negotiate per connection unless HBA enforces SSL. (admin/ssl.html) [docs only]
- Auth methods in HBA: `trust` (default; username taken as is), `password` (cleartext on the wire unless SSL; PBKDF2-SHA512 hashed at rest), `cert` (client certificate, CN must equal the user), `jwt`. `auth.host_based.enabled: true` is the stock `crate.yml` default;
  with it disabled "CrateDB trusts all connections". [docs only] (admin/auth/*.html)
- (code) `dibi-db` connects with `NoTls`; a CrateDB with SSL enabled and `ssl: true` HBA entries will refuse it, and password auth would go in clear text. Add TLS before offering password profiles.

### 7.6 Statistics and `ANALYZE` [verified live]

`ANALYZE` (no arguments, cluster-wide; also runs automatically about daily) returned `ANALYZE 1` and made `pg_class.reltuples` for a 1M-row table jump from `-1.0` to `1000000.0`.
`pg_stats` exists (columns differ from PostgreSQL: no `schema_name`; query `tablename`, `attname`, ...).

### 7.7 Error codes [verified live]

| Situation | SQLSTATE | Message |
|---|---|---|
| unknown relation | `42P01` | `Relation 'doc.nope' unknown` |
| unknown schema | `3F000` | `Schema 'nope' unknown` |
| unknown column | `42703` | `Column nope unknown` |
| syntax | `42601` | `line 1:1: mismatched input 'selec' expecting {...}` (the `expecting` list is long) |
| duplicate primary key | `23505` | `A document with the same primary key exists already` |
| relation exists | `42P07` | `Relation 'doc.rt_t1' already exists.` |
| unknown function | `0A000` | `Unknown function: nofn(1)` |
| division by zero | `22000` | `/ by zero` |
| **NOT NULL, CHECK, cast failure, generated mismatch, length, PK update, missing PK column, strict object, DML on view/sys, KILL parse, unknown SET, job killed, statement timeout** | **`XX000`** | message text only (see sections 4 and 6) |

Classify by message prefix. The server also puts a Java stack trace into the error's `W` ("where") field for some errors (`psql` prints it as `CONTEXT:`);
ignore it in UIs.

### 7.8 `pg_catalog` / psql quirks that break introspection

Covered in 2.6. Also: `SHOW TABLES` ignores the current schema; `SHOW COLUMNS` is alphabetical; `PREPARE` is not supported over SQL (`mismatched input 'prepare'`); `DISCARD`, `DEALLOCATE`, `DECLARE ... CURSOR`, `FETCH`, `CLOSE`
are supported syntax (see the parser's expecting-list).

### 7.9 Environment incident worth knowing (disk watermark) [verified live]

For several minutes new tables stayed **RED** (`sys.health` `missing_shards > 0`): `CREATE TABLE` returned only after 30 s, the server logged `CREATE TABLE ... was not acknowledged`,
and the first `INSERT` into a new partitioned table logged `Table partitions created, but the operation timed out while waiting for enough shards to be started. Timeout=30s`.
Cause: the sandbox disk looks 90% full to CrateDB (`high disk watermark [90%] exceeded ... free: 24.4gb[9.6%]`), so no shard is allocated. Tables created before the first disk probe (`rt_t1`) were GREEN. The tables turned GREEN later, after the
repository's CLAUDE.md remedy (`SET GLOBAL TRANSIENT "cluster.routing.allocation.disk.watermark.*"`) was applied by someone else; this research did **not** change any cluster setting.
A GUI that creates tables should surface `sys.health` (`SELECT health, missing_shards FROM sys.health WHERE table_schema = ? AND table_name = ?`) and tolerate slow DDL.

---

## 8. Other things a DBeaver/TablePlus-class client should special-case

- **Blob tables** (`CREATE BLOB TABLE rt_blob CLUSTERED INTO 2 SHARDS`, `DROP BLOB TABLE`): live in schema `blob`, columns `digest text, last_modified timestamptz`, `clustered_by = digest`; rows are visible with `select * from blob.rt_blob`,
  content is uploaded over HTTP (`/_blobs/...`), not SQL. Show them read-only, no grid editing, no `SHOW CREATE`. [verified live]
- **`COPY TO` / `COPY FROM`** are SQL statements executed on the server nodes (`COPY t TO DIRECTORY '/path'`, `COPY t FROM 'file:///...' WITH (...) RETURN SUMMARY`); paths and URIs are server-side. The PG `COPY` sub-protocol is **not** supported:
  `COPY t TO STDOUT` -> `Using COPY TO without specifying a DIRECTORY is not supported`; `COPY t FROM stdin` -> parse error. For client-side import/export build CSV in the client and batch single-row INSERTs. [verified live (errors) + docs only (syntax)]
- **Maintenance statements:** `REFRESH TABLE t [PARTITION (col=v)]`, `OPTIMIZE TABLE t [PARTITION ...] [WITH (max_num_segments=n)]` (`OPTIMIZE 1`), `ANALYZE` (7.6), `ALTER TABLE t SET (refresh_interval = ..., number_of_replicas = ...)` /
  `ALTER TABLE t RESET (...)` (tag `ALTER -2`), `ALTER TABLE t ADD COLUMN ...` (generated column only on an empty table; inline `CONSTRAINT name CHECK (...)` on ADD COLUMN works);
  `CREATE TABLE ... CLUSTERED BY (c) INTO n SHARDS PARTITIONED BY (p) WITH (...)`. `OPTIMIZE` takes `WITH (optimization_parameter [= value])` [docs only]. [verified live: refresh/optimize/analyze/alter set/reset/add column/check]
- **Users and privileges:** `sys.users` (`name`, `superuser`), `sys.roles`, `sys.privileges` (`class, grantee, grantor, ident, state, type`; empty here), SQL `CREATE USER/ROLE`, `GRANT/DENY/REVOKE DQL|DML|DDL|AL ON ...`. A user without DQL on a relation gets
  permission errors. [verified live (tables) + docs only (statements)]
- **Snapshots:** `sys.repositories`, `sys.snapshots`, `sys.snapshot_restore` (empty here); `CREATE REPOSITORY`, `CREATE SNAPSHOT`, `RESTORE SNAPSHOT` [docs only].
- **Monitoring tables worth surfacing:** `sys.health` (table health, missing/under-replicated shards), `sys.shards` (`num_docs`, `size`, `state`, `routing_state`, `"primary"`, per partition), `sys.nodes` (heap, fs free space, version), `sys.cluster`, `sys.cluster_health`,
  `sys.checks` / `sys.node_checks` (2 checks, none failing), `sys.jobs` / `sys.operations` (running), `sys.jobs_log` / `sys.operations_log` (recent), `sys.sessions`, `sys.allocations` (why a shard is unassigned), `sys.segments`, `sys.summits` (demo data). [verified live]
- **Full text:** `"ft" TEXT INDEX USING FULLTEXT WITH (analyzer = 'english')`, `"c" TEXT INDEX OFF`, `MATCH(ft, 'run fox')` in WHERE (returned the row with `_score` 0.26 for `ft = 'The quick brown foxes were running quickly'`), `_score` as a selectable column;
  `MATCH(ft) USING best_fields AGAINST (...)` is not the syntax (parse error). Available analyzers/tokenizers/filters: `information_schema.routines` with `routine_type` in `ANALYZER` (45), `TOKENIZER` (16), `TOKEN_FILTER` (61), `CHAR_FILTER` (3). Index
  definitions appear inline in `SHOW CREATE TABLE` (2.5). [verified live]
- **Other data-model facts:** nested arrays (`array(array(int))`) are supported and printed as JSON; objects print as JSON with unspecified key order; `ip` prints as text; `geo_point` as a PG `point` (lon first); `float_vector` as `float4[]` text.
  `CHECK` constraints, `DEFAULT`, `GENERATED ALWAYS AS`, `NOT NULL` all enforce on write (`Failed CONSTRAINT age_pos CHECK ("age" >= 0) for values: [-1]`).
  Foreign data wrappers: `CREATE SERVER s FOREIGN DATA WRAPPER jdbc OPTIONS (url '...')` + `CREATE FOREIGN TABLE`; foreign tables are listed with `table_type = 'FOREIGN'`, read-only. Docs: a `jdbc` server pointing at localhost is restricted to the `crate` superuser unless `fdw.allow_local` is set (admin/fdw.html) [docs only]; creating one as `crate` worked. [verified live]
- **Views:** `CREATE VIEW`, listed with `table_type = 'VIEW'`, definition in `information_schema.views`, read-only. [verified live]
- **Shards/replicas display:** show `number_of_shards`, `number_of_replicas` (text, ranges like `0-1`), `clustered_by`, `partitioned_by`, partition list, and `health`.

---

## 9. Verified statement cookbook (what dibi-db can emit)

```sql
-- identity + OCC columns for a grid page (PK = id; hidden columns appended)
SELECT *, "_seq_no", "_primary_term" FROM "doc"."t" ORDER BY "id" LIMIT 100;
SELECT *, "_id", "_seq_no", "_primary_term" FROM "doc"."t" ORDER BY <user column> LIMIT 100 OFFSET 0;   -- PK-less
SELECT *, "_seq_no", "_primary_term" FROM "doc"."t" WHERE "id" > '<last>' ORDER BY "id" LIMIT 100;      -- keyset

-- edits (one statement each, read CommandComplete)
INSERT INTO "doc"."t" ("id","name") VALUES ('1','x') RETURNING *, "_seq_no", "_primary_term";
UPDATE "doc"."t" SET "name" = 'y' WHERE "id" = '1' AND "_seq_no" = 14 AND "_primary_term" = 1 RETURNING *, "_seq_no", "_primary_term";
UPDATE "doc"."t" SET "name" = 'y' WHERE "_id" = 'sWQj...' AND "_seq_no" = 1 AND "_primary_term" = 1;     -- PK-less
DELETE FROM "doc"."t" WHERE "id" = '1' AND "_seq_no" = 14 AND "_primary_term" = 1;
REFRESH TABLE "doc"."t";

-- metadata
SELECT schema_name FROM information_schema.schemata WHERE schema_name NOT IN ('information_schema','pg_catalog','sys') ORDER BY 1;
SELECT table_name, table_type FROM information_schema.tables WHERE table_schema = '<s>' ORDER BY 1;
SELECT column_name, data_type, is_nullable, column_default, is_generated, generation_expression, ordinal_position, character_maximum_length
  FROM information_schema.columns WHERE table_schema = '<s>' AND table_name = '<t>' AND column_details['path'] = [] ORDER BY ordinal_position;
SELECT column_name FROM information_schema.key_column_usage WHERE table_schema = '<s>' AND table_name = '<t>' ORDER BY ordinal_position;
SELECT clustered_by, partitioned_by, number_of_shards, number_of_replicas FROM information_schema.tables WHERE table_schema = '<s>' AND table_name = '<t>';
SHOW CREATE TABLE "<s>"."<t>";
SELECT sum(num_docs) FROM sys.shards WHERE schema_name = '<s>' AND table_name = '<t>' AND "primary";
```

All of these ran against 6.5.0 as written (with the identifiers filled in), including `RETURNING *, "_seq_no", "_primary_term"` on INSERT and UPDATE, text
literals for an int PK in `WHERE "id" = '1'` and `"id" > '1'`, and `DELETE ... AND "_seq_no" = 99` -> `DELETE 0`.

---

## 10. Open items / not verified

- Password and certificate authentication, TLS handshake: no server configured for them here [docs only].
- `COPY FROM`/`TO DIRECTORY`, snapshots, `GRANT`/`DENY`: statements not executed (shared server).
- `KILL ALL` was intentionally not run (shared server).
- The 6.5.0 source of the docs is not available offline; docs were read from the master branch (6.6.0-dev). Differences listed as `[DOCS != LIVE]` are against that text.
- `_id` for compound PK was decoded by inspection (`AgExBGFjbWU=` = base64 of `02 01 31 04 61 63 6d 65`); use the value returned by the server, do not construct it.
- Cluster-wide effects of this research: one `ANALYZE` (refreshes statistics for all tables) and one `OPTIMIZE TABLE doc.rt_t1`; session-level `SET`s on private connections only.

## Types and names: what the test matrix found (CrateDB 6.5.0)

Verified by `crates/dibi-db/tests/types.rs` and `shapes.rs`, through the PostgreSQL wire protocol:

- `bigint`: `Long.MAX_VALUE` (9223372036854775807) and `Long.MIN_VALUE` are refused by the server with "exceeds allowed range", quoted or not.
  Everything else is exact, including `9007199254740993` (2^53 + 1): text is not routed through a double.
- Display forms (what the grid shows, and what can be typed back): `boolean` `t`/`f`; `timestamp with time zone` `2026-11-05 10:20:30.000+00`;
  `timestamp without time zone` `2026-11-05 10:20:30.000`; `geo_point` `(1.0,2.0)`; `numeric(12,3)` `12345.500`; `ip` as typed; `object` as JSON;
  `bit(4)` `1010` (accepts `'1010'`); arrays as `{"a","b",NULL}` with **numbers quoted** (`{"1","2"}`), which is why `value_sql` rebuilds them as `ARRAY[...]`.
- `float_vector(n)` prints like an array (`{"1.0","2.0"}`) but does **not** accept that text; it takes an array constructor. `value_sql` writes `ARRAY[...]`
  from either `{"1.0","2.0"}` or `[1, 2]`.
- A table or schema name cannot contain a space, `"`, `\`, `<`, `>`, `*`, `?`, `|`, `,` or `/` ("Relation name ... is invalid"); capitals and unicode are fine, and a
  column name may contain spaces.
- A plain `INSERT` is visible to `SELECT` only after the next refresh (about a second); DiBi's own writes run `REFRESH TABLE`, a statement typed in the editor does not.
- Object sub-columns appear as extra `information_schema.columns` rows named `obj['a']`; `table_info` keeps only the top-level ones (CrateDB only: PostgreSQL allows
  brackets in column names).

