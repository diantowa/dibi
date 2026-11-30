//! Every common column type, written and read back through the same code the grid uses
//! (`Change` -> `apply` -> `page`), on PostgreSQL and on CrateDB.
//!
//! The property under test is the one a user relies on: **what the grid shows can be saved again, and what is saved
//! is what comes back**. For each column the test
//!
//! 1. inserts a value typed as text,
//! 2. reads it back and compares it with the display form the server is known to use,
//! 3. saves that display form again and checks nothing moved (editing a cell without changing it is harmless),
//! 4. updates to a second value, then to NULL,
//! 5. does the same for all columns at once in one row.
//!
//! Every failure is collected and reported together, so one run shows every type that misbehaves.
//!
//! Needs the servers described in `integration.rs`; skipped without them unless `DIBI_REQUIRE_DB=1`.

use std::collections::HashMap;

mod common;

use common::{connect_or_skip, crate_profile, postgres_profile};
use dibi_db::{Change, Connection, RowKey, TableInfo, quote_ident};

/// One column of the matrix: its type, a first and a second value as the user would type them, and, when the
/// server shows a value differently from how it was typed, the display form (`None` means "as typed").
struct Case {
    column: &'static str,
    ty: &'static str,
    first: &'static str,
    second: &'static str,
    shown1: Option<&'static str>,
    shown2: Option<&'static str>,
}

fn c(column: &'static str, ty: &'static str, first: &'static str, second: &'static str) -> Case {
    Case {
        column,
        ty,
        first,
        second,
        shown1: None,
        shown2: None,
    }
}

impl Case {
    fn shows(mut self, first: &'static str, second: &'static str) -> Self {
        self.shown1 = Some(first);
        self.shown2 = Some(second);
        self
    }
    fn shows_second(mut self, second: &'static str) -> Self {
        self.shown2 = Some(second);
        self
    }
    fn expected1(&self) -> &'static str {
        self.shown1.unwrap_or(self.first)
    }
    fn expected2(&self) -> &'static str {
        self.shown2.unwrap_or(self.second)
    }
}

type Row = HashMap<String, Option<String>>;

/// The rows of the table by id, every column as the grid would show it.
async fn rows(conn: &Connection, schema: &str, table: &str, info: &TableInfo) -> HashMap<i64, Row> {
    let page = conn.page(schema, table, info, 0, 1000).await.unwrap();
    let id = page.columns.iter().position(|c| c == "id").unwrap();
    page.rows
        .iter()
        .map(|row| {
            let key: i64 = row[id].as_deref().unwrap().parse().unwrap();
            let cells = page.columns.iter().cloned().zip(row.iter().cloned());
            (key, cells.collect())
        })
        .collect()
}

fn id_key(id: i64) -> RowKey {
    vec![("id".to_string(), Some(id.to_string()))].into()
}

fn text(value: &str) -> Option<String> {
    Some(value.to_string())
}

async fn matrix(conn: &Connection, schema: &str, table: &str, prelude: &[&str], cases: Vec<Case>) {
    let q = format!("{}.{}", quote_ident(schema), quote_ident(table));
    for sql in prelude {
        conn.execute(sql, 10)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e:#}"));
    }
    conn.execute(&format!("DROP TABLE IF EXISTS {q}"), 10)
        .await
        .unwrap();
    let columns = cases
        .iter()
        .map(|c| format!("{} {}", quote_ident(c.column), c.ty))
        .collect::<Vec<_>>()
        .join(", ");
    conn.execute(
        &format!("CREATE TABLE {q} (id INT PRIMARY KEY, {columns})"),
        60,
    )
    .await
    .unwrap_or_else(|e| panic!("CREATE TABLE failed: {e:#}"));
    let info = conn.table_info(schema, table).await.unwrap();
    let mut failures: Vec<String> = Vec::new();
    let mut fail = |case: &Case, step: &str, detail: String| {
        failures.push(format!("{} ({}) {step}: {detail}", case.column, case.ty));
    };

    // 1+2. One row per column, so a column that cannot be written is named instead of sinking the whole insert.
    for (i, case) in cases.iter().enumerate() {
        let id = i as i64 + 1;
        let change = Change::Insert {
            values: vec![
                ("id".into(), text(&id.to_string())),
                (case.column.into(), text(case.first)),
            ],
        };
        if let Err(e) = conn.apply(schema, table, &info, &[change]).await {
            fail(case, "insert", format!("{e:#}"));
        }
    }
    let stored = rows(conn, schema, table, &info).await;
    let mut shown: HashMap<&str, Option<String>> = HashMap::new();
    for (i, case) in cases.iter().enumerate() {
        let id = i as i64 + 1;
        let Some(row) = stored.get(&id) else {
            continue; // the insert failed and was reported
        };
        let value = row[case.column].clone();
        if value.as_deref() != Some(case.expected1()) {
            fail(
                case,
                "insert then read",
                format!(
                    "typed {:?}, expected to show {:?}, got {:?}",
                    case.first,
                    case.expected1(),
                    value
                ),
            );
        }
        // The other columns of that row stay NULL.
        for other in cases.iter().filter(|o| o.column != case.column) {
            if row[other.column].is_some() {
                fail(
                    other,
                    "insert",
                    format!(
                        "row {id} should have left it NULL, got {:?}",
                        row[other.column]
                    ),
                );
            }
        }
        if std::env::var_os("DIBI_SHOW_TYPES").is_some() {
            eprintln!(
                "{:<12} {:<28} typed {:<40?} shows {:?}",
                case.column, case.ty, case.first, value
            );
        }
        shown.insert(case.column, value);
    }

    // 3. Save what is shown, unchanged: nothing may move.
    for (i, case) in cases.iter().enumerate() {
        let id = i as i64 + 1;
        let Some(Some(value)) = shown.get(case.column) else {
            continue;
        };
        let change = Change::Update {
            key: id_key(id),
            set: vec![(case.column.into(), Some(value.clone()))],
        };
        if let Err(e) = conn.apply(schema, table, &info, &[change]).await {
            fail(case, "save what is shown", format!("{value:?}: {e:#}"));
        }
    }
    let again = rows(conn, schema, table, &info).await;
    for (i, case) in cases.iter().enumerate() {
        let id = i as i64 + 1;
        if let (Some(before), Some(after)) = (
            shown.get(case.column),
            again.get(&id).map(|r| &r[case.column]),
        ) && before != after
        {
            fail(
                case,
                "save what is shown",
                format!("{before:?} became {after:?}"),
            );
        }
    }

    // 4a. A second value.
    for (i, case) in cases.iter().enumerate() {
        let id = i as i64 + 1;
        let change = Change::Update {
            key: id_key(id),
            set: vec![(case.column.into(), text(case.second))],
        };
        if let Err(e) = conn.apply(schema, table, &info, &[change]).await {
            fail(case, "update", format!("{:?}: {e:#}", case.second));
        }
    }
    let updated = rows(conn, schema, table, &info).await;
    for (i, case) in cases.iter().enumerate() {
        let id = i as i64 + 1;
        if let Some(row) = updated.get(&id)
            && row[case.column].as_deref() != Some(case.expected2())
        {
            fail(
                case,
                "update then read",
                format!(
                    "typed {:?}, expected to show {:?}, got {:?}",
                    case.second,
                    case.expected2(),
                    row[case.column]
                ),
            );
        }
    }

    // 4b. NULL.
    for (i, case) in cases.iter().enumerate() {
        let id = i as i64 + 1;
        let change = Change::Update {
            key: id_key(id),
            set: vec![(case.column.into(), None)],
        };
        if let Err(e) = conn.apply(schema, table, &info, &[change]).await {
            fail(case, "set NULL", format!("{e:#}"));
        }
    }
    let nulled = rows(conn, schema, table, &info).await;
    for (i, case) in cases.iter().enumerate() {
        let id = i as i64 + 1;
        if let Some(row) = nulled.get(&id)
            && row[case.column].is_some()
        {
            fail(case, "set NULL", format!("still {:?}", row[case.column]));
        }
    }

    // 5. All columns in one row: insert, update everything at once, delete.
    let all = 1000;
    let insert = Change::Insert {
        values: std::iter::once(("id".to_string(), text(&all.to_string())))
            .chain(cases.iter().map(|c| (c.column.to_string(), text(c.first))))
            .collect(),
    };
    match conn.apply(schema, table, &info, &[insert]).await {
        Err(e) => failures.push(format!("whole-row insert: {e:#}")),
        Ok(_) => {
            let update = Change::Update {
                key: id_key(all),
                set: cases
                    .iter()
                    .map(|c| (c.column.to_string(), text(c.second)))
                    .collect(),
            };
            if let Err(e) = conn.apply(schema, table, &info, &[update]).await {
                failures.push(format!("whole-row update: {e:#}"));
            }
            let whole = rows(conn, schema, table, &info).await;
            for case in &cases {
                let got = &whole[&all][case.column];
                if got.as_deref() != Some(case.expected2()) {
                    failures.push(format!(
                        "{} ({}) whole-row update then read: expected {:?}, got {got:?}",
                        case.column,
                        case.ty,
                        case.expected2()
                    ));
                }
            }
        }
    }

    // Delete everything the test made and make sure the rows are gone.
    let existing = rows(conn, schema, table, &info).await;
    let deletes: Vec<Change> = whole_ids(&cases, all)
        .into_iter()
        .filter(|id| existing.contains_key(id))
        .map(|id| Change::Delete { key: id_key(id) })
        .collect();
    if let Err(e) = conn.apply(schema, table, &info, &deletes).await {
        failures.push(format!("delete: {e:#}"));
    }
    let left = rows(conn, schema, table, &info).await;
    if !left.is_empty() {
        failures.push(format!("delete: {} rows are still there", left.len()));
    }
    conn.execute(&format!("DROP TABLE {q}"), 10).await.unwrap();
    assert!(
        failures.is_empty(),
        "{} problems on {:?}:\n  {}",
        failures.len(),
        conn.dialect(),
        failures.join("\n  ")
    );
}

fn whole_ids(cases: &[Case], all: i64) -> Vec<i64> {
    (1..=cases.len() as i64)
        .chain(std::iter::once(all))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_types_round_trip() {
    let Some(conn) = connect_or_skip(&postgres_profile()).await else {
        return;
    };
    let cases = vec![
        c("c_int2", "smallint", "12", "-7"),
        c("c_int4", "integer", "2147483647", "-2147483648"),
        c(
            "c_int8",
            "bigint",
            "9223372036854775807",
            "-9223372036854775808",
        ),
        c("c_numeric", "numeric(12,3)", "12345.5", "-0.001").shows("12345.500", "-0.001"),
        c("c_real", "real", "1.5", "-2.25"),
        c("c_double", "double precision", "3.141592653589793", "1e100").shows_second("1e+100"),
        c("c_bool", "boolean", "true", "false").shows("t", "f"),
        c("c_text", "text", "o'neil \\ back\nline é 日本 \"q\"", ""),
        c("c_varchar", "varchar(20)", "abc", "xyz"),
        c("c_char", "char(3)", "ab", "x").shows("ab ", "x  "),
        c("c_date", "date", "2026-11-05", "1999-12-31"),
        c("c_time", "time", "10:20:30", "23:59:59.123456"),
        c("c_timetz", "timetz", "10:20:30+02", "01:02:03-05"),
        c(
            "c_ts",
            "timestamp",
            "2026-11-05 10:20:30.5",
            "1999-12-31 23:59:59",
        ),
        c(
            "c_tstz",
            "timestamptz",
            "2026-11-05 10:20:30+00",
            "1999-12-31 23:59:59+00",
        ),
        c("c_interval", "interval", "1 day 02:03:04", "3 mons").shows("1 day 02:03:04", "3 mons"),
        c(
            "c_uuid",
            "uuid",
            "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11",
            "00000000-0000-0000-0000-000000000000",
        ),
        c("c_json", "json", "{\"a\": 1}", "[1, 2]"),
        c("c_jsonb", "jsonb", "{\"a\": 1}", "{\"b\": [1, 2]}"),
        c("c_bytea", "bytea", "\\x0102ff", "\\x"),
        c("c_inet", "inet", "192.168.0.1/24", "::1"),
        c("c_cidr", "cidr", "10.0.0.0/8", "2001:db8::/32"),
        c("c_mac", "macaddr", "08:00:2b:01:02:03", "00:00:00:00:00:00"),
        c("c_bit", "bit(4)", "1010", "0001"),
        c("c_varbit", "varbit", "101", "1"),
        c("c_int_arr", "integer[]", "{1,2,3}", "{}"),
        c("c_text_arr", "text[]", "{\"a b\",\"c,d\",NULL}", "{x}"),
        c("c_enum", "typematrix_mood", "happy", "sad"),
        c("c_point", "point", "(1,2)", "(3.5,-4)"),
        c("c_range", "int4range", "[1,10)", "empty"),
        c("c_tsvector", "tsvector", "'a':1 'b':2", "'x'"),
        c("c_xml", "xml", "<a>1</a>", "<b/>"),
    ];
    matrix(
        &conn,
        "public",
        "types_matrix_pg",
        &[
            "DROP TABLE IF EXISTS types_matrix_pg",
            "DROP TYPE IF EXISTS typematrix_mood",
            "CREATE TYPE typematrix_mood AS ENUM ('sad', 'ok', 'happy')",
        ],
        cases,
    )
    .await;
    conn.execute("DROP TYPE IF EXISTS typematrix_mood", 10)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn cratedb_types_round_trip() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    let cases = vec![
        c("c_short", "smallint", "12", "-7"),
        c("c_int", "integer", "2147483647", "-2147483648"),
        // CrateDB itself refuses Long.MAX_VALUE and Long.MIN_VALUE ("exceeds allowed range"), even unquoted.
        c(
            "c_long",
            "bigint",
            "9223372036854775806",
            "-9223372036854775807",
        ),
        c("c_float", "real", "1.5", "-2.25"),
        c("c_double", "double precision", "3.141592653589793", "-0.5"),
        c("c_bool", "boolean", "true", "false").shows("t", "f"),
        c("c_text", "text", "o'neil \\ back\nline é 日本 \"q\"", ""),
        c("c_varchar", "varchar(20)", "abc", "xyz"),
        c(
            "c_ts",
            "timestamp with time zone",
            "2026-11-05T10:20:30Z",
            "1999-12-31T23:59:59.5Z",
        )
        .shows("2026-11-05 10:20:30.000+00", "1999-12-31 23:59:59.500+00"),
        c(
            "c_ts_local",
            "timestamp without time zone",
            "2026-11-05T10:20:30",
            "1999-12-31T23:59:59",
        )
        .shows("2026-11-05 10:20:30.000", "1999-12-31 23:59:59.000"),
        c("c_ip", "ip", "192.168.0.1", "::1"),
        c("c_object", "object(dynamic)", "{\"a\":1}", "{\"b\":[1,2]}"),
        c("c_int_arr", "array(integer)", "{1,2,3}", "{}").shows("{\"1\",\"2\",\"3\"}", "{}"),
        c(
            "c_text_arr",
            "array(text)",
            "{\"a b\",\"c\",NULL}",
            "{\"x\"}",
        ),
        c("c_point", "geo_point", "(1,2)", "(3.5,-4)").shows("(1.0,2.0)", "(3.5,-4.0)"),
        c("c_numeric", "numeric(12,3)", "12345.5", "-0.001").shows("12345.500", "-0.001"),
        c("c_bit", "bit(4)", "1010", "0001"),
        // A vector prints like an array and is typed like one; both forms are written.
        c(
            "c_vector",
            "float_vector(3)",
            "[1,2,3]",
            "{\"0.5\",\"0.5\",\"0.5\"}",
        )
        .shows("{\"1.0\",\"2.0\",\"3.0\"}", "{\"0.5\",\"0.5\",\"0.5\"}"),
    ];
    matrix(&conn, "doc", "types_matrix_crate", &[], cases).await;
}
