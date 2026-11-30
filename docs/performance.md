# Performance on huge tables

The reason this exists: on CrateDB with very large tables (many rows, and many columns), general database tools
can take up to an hour to load a result. DiBi has to stay fast there. This page records what was measured, what
changed because of it, and what has not been proven.

Everything here was measured with DiBi's own code against a CrateDB 6.5.0 single node (4 shards, no replicas)
in a 4-core container, over the PostgreSQL wire protocol on localhost. **No other tool was measured**, so there is no
claim about DBeaver or anyone else. The office-scale case (the one-hour wait) has not been reproduced; the tables
below are 3 million rows and 901 columns. Network latency to a real cluster adds to every number.

## Reproduce

```bash
scripts/bench-data.sh                              # doc.bench_tall (3M rows x 12 cols), doc.bench_wide (20k rows x 901 cols)
cargo run --release -p dibi-db --example bench   # timings below
scripts/measure-memory.sh                          # peak RSS of the GUI with a table open
```

## What the problems were, and the fix for each

| Problem | Before | After | Fix |
|---|---|---|---|
| `SELECT * FROM big_table` with a 5,000-row cap | **39,177 ms** on 2.1M rows (the rest of the table was downloaded and thrown away) | **138 ms** on 3M rows | At the cap, cancel the statement on the server instead of draining it (`Connection::execute`). Only plain reads are cancelled; writes, `RETURNING` and multi-statement batches still run to the end (`is_read_only`). |
| Page 1,500,000 of a table (`OFFSET`) | 945 ms; 1,794 ms at 99% | **38 ms** | Keyset paging on the primary key (`Position::After/Before/Last/At`), compound keys expanded by hand because CrateDB has no row-value comparison. |
| Jump to the last page | needs a count and a deep `OFFSET` (1.8 s) | **88 ms** | `ORDER BY pk DESC LIMIT n`, then reversed. |
| Row count in the header | `count(*)`: 1.6 ms on CrateDB | unchanged | Exact and cheap on CrateDB; an estimate (`pg_class.reltuples`, shown as `~`) on PostgreSQL, where `count(*)` scans the table. |
| 901 columns, 200 rows | 82 ms and 1.1 MB per page; the old table widget laid out every column, thousands of widgets per frame | page unchanged; **drawing cost depends on the window, not the table** | Own painter-based grid, virtualized in rows and columns (`visible_cols`, `visible_rows`). egui_extras was dropped. |
| Only a few columns needed | 82 ms, 1,143 KiB | **6.8 ms, 24 KiB** (20 of 901 columns) | Column chooser; the primary key is always read. Fewer columns means less work on the server and the wire. |
| A 5 MB JSON cell in 5,000 rows | 25 GB of memory | each cell kept to 4 KiB | `CELL_CAP`; cut cells are marked in `QueryResult::clipped` and are read-only so a truncated value can never be written back. |
| Catalog on a schema with thousands of tables | n/a | table names load per schema, table metadata only when a table is opened | No up-front crawl of `information_schema.columns`. |

Raw numbers from the last run (3M rows / 20k rows x 901 columns):

```
== doc.bench_tall                                   == doc.bench_wide
table_info                 24.4 ms                  table_info                 23.7 ms
page, First                47.1 ms                  page, First                82.0 ms  (901 cols, 1143 KiB)
row_count                   1.6 ms                  row_count                   3.9 ms
page, OFFSET at 50%       945.2 ms                  page, OFFSET at 50%        76.3 ms
page, OFFSET at 99%      1793.7 ms                  page, 20 chosen columns     6.8 ms  (24 KiB)
page, keyset After 50%     38.0 ms                  page, keyset After 50%     62.4 ms
page, keyset Before 50%    52.2 ms                  page, Last                 66.0 ms
page, Last                 88.0 ms                  SELECT * capped at 5000   862.1 ms  (29 MB of text)
SELECT * capped at 5000   137.7 ms
```

The 862 ms for the wide capped result is real transfer: 5,000 rows x 901 columns is 29 MB of text. Choose fewer columns, or
page the table instead of running a bare `SELECT *`.

## Sort, filter and "Load more"

- **Filter** (`PageRequest::filter`): a `WHERE` condition typed above the grid, or "Filter: col = value" from a cell's menu. It
  combines with keyset paging, and the header count follows it (`row_count` with the condition: 3,000,000 -> 33,334 for `age = 5`).
  `validate_filter` rejects `;`, comments, unbalanced parentheses, unterminated quotes, `\` and `$`, so one message cannot carry a
  second statement. It is a guard against accidents, not a security boundary: the SQL editor can run anything.
- **Sort** (`PageRequest::sort`): click a header (ascending, descending, off). The primary key is appended as a tie-break. A sorted
  page is read by offset, because a key position only exists for the primary key order; the last page reverses the order instead of
  counting. Sorting is the server's work: on 3M rows, `ORDER BY score, id` took 2.7 s unfiltered and `... DESC` with a filter took 6 s
  in CrateDB itself (about 60 ms when the sorted column's values were cached). The UI stays responsive and Cancel works while it runs.
- **Load more** for a query typed in the editor: a plain read opens a server-side cursor (`DECLARE`/`FETCH`, inside a transaction block on both
  PostgreSQL and CrateDB). The first 500 rows arrived in 14 ms on 3M rows, and a cursor over `generate_series(1, 200000000)` answers at once.
  Each "Load more" fetches `400,000 / columns` rows (100 to 5,000), so a 900-column result and a 3-column one cost about the same.
  Any other statement on the connection closes the cursor first (on PostgreSQL it holds a transaction).
- **Memory ceiling for a query result**: `MAX_RESULT_CELLS = 450,000`. Measured: 1,500,000 cells took the process from 113 MiB to 211 MiB
  (about 65 bytes per cell), which broke the 150 MiB budget; at 450,000 cells the worst case is 147 MiB. When the ceiling is reached the
  status bar says so. Storing a result as one buffer plus offsets would remove most of that per-cell cost and allow far larger results.

## A CrateDB stall, and how it is handled

While stress-testing, `INSERT` of a duplicate primary key occasionally never got an answer (1 test run in 6 to 10, with
several tests creating and dropping tables at once). From the server's side the statement had finished in about a millisecond with a
version-conflict error (`sys.jobs_log`), and no job was left running, so the error response was never delivered or never
read. The same symptom was seen independently by the research pass (`docs/cratedb.md` 1.6). A plain `psql` loop could not
reproduce it, so the exact trigger is not known.

What DiBi does:

1. Inserts into CrateDB tables with a primary key are sent with `ON CONFLICT (pk) DO NOTHING`, and a count of 0 is reported
   as "a row with this primary key already exists". This avoids the failing path: **0 hangs in 40 runs** after the change.
   The preview still shows the plain `INSERT`.
2. Every write statement has a 60 s limit (`WRITE_TIMEOUT`). If a statement gets no answer, the connection is closed
   (its state is unknown), the app shows a message saying how many changes were confirmed, and the user reconnects.
   Other execution-time errors (NOT NULL, CHECK) may hit the same stall; this is the safety net for them.
3. `DIBI_TRACE=1` prints every statement `dibi-db` sends, which is how the stuck statement was found.

## Not done yet

- Reads have no timeout beyond the user's Cancel button.
- A query result stops at 450,000 cells (see above); a compact result store would raise that.
- Table pages read all chosen columns for the page; reading only the visible columns while scrolling horizontally would
  help tables with hundreds of heavy columns.
- Prefetching the next page while the user reads the current one.
- A sorted table is paged by offset, so deep pages of a sorted view are slower than the keyset pages of an unsorted one.
- Nothing has been measured against a multi-node cluster, replicas, or a remote network.
