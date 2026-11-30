//! Tables the way people really name and shape them: mixed case, spaces, unicode, reserved words, other schemas,
//! composite keys, no key at all, nothing in them, views. On PostgreSQL and CrateDB, through the code the grid uses.
//!
//! Needs the servers described in `integration.rs`; skipped without them unless `DIBI_REQUIRE_DB=1`.

mod common;

use common::{connect_or_skip, crate_profile, postgres_profile};
use dibi_db::{
    Change, Connection, Dialect, Identity, PageRequest, Position, RowKey, SortKey, quote_ident,
};

fn cell(name: &str, value: &str) -> (String, Option<String>) {
    (name.to_string(), Some(value.to_string()))
}

fn key(pairs: &[(&str, &str)]) -> RowKey {
    pairs
        .iter()
        .map(|(n, v)| cell(n, v))
        .collect::<Vec<_>>()
        .into()
}

fn default_schema(conn: &Connection) -> &'static str {
    match conn.dialect() {
        Dialect::Postgres => "public",
        Dialect::CrateDb => "doc",
    }
}

async fn drop_table(conn: &Connection, schema: &str, table: &str) {
    let _ = conn
        .execute(
            &format!(
                "DROP TABLE IF EXISTS {}.{}",
                quote_ident(schema),
                quote_ident(table)
            ),
            30,
        )
        .await;
}

/// Names that need quoting, in a schema that is not the default, with a text key.
async fn odd_names(conn: &Connection, schema: &str, table: &str, id: &str, label: &str) {
    drop_table(conn, schema, table).await;
    let q = format!("{}.{}", quote_ident(schema), quote_ident(table));
    conn.execute(
        &format!(
            "CREATE TABLE {q} ({} INT PRIMARY KEY, {} TEXT, {} INT)",
            quote_ident(id),
            quote_ident(label),
            quote_ident("order")
        ),
        60,
    )
    .await
    .unwrap_or_else(|e| panic!("{:?}: CREATE TABLE {q}: {e:#}", conn.dialect()));

    // The explorer must list it under exactly this name, and table_info must see the key.
    let objects = conn.objects(schema, "tables").await.unwrap();
    assert!(
        objects.iter().any(|o| o.name == table),
        "{:?}: {table:?} missing from {:?}",
        conn.dialect(),
        objects.iter().map(|o| &o.name).collect::<Vec<_>>()
    );
    let info = conn.table_info(schema, table).await.unwrap();
    assert_eq!(info.primary_key, vec![id.to_string()], "{table}");
    assert_eq!(info.columns.len(), 3, "{table}: {:?}", info.columns);

    let inserts: Vec<Change> = (1..=5)
        .map(|n| Change::Insert {
            values: vec![
                cell(id, &n.to_string()),
                cell(label, &format!("it's \"{n}\" é日本")),
                cell("order", &(10 - n).to_string()),
            ],
        })
        .collect();
    conn.apply(schema, table, &info, &inserts).await.unwrap();

    // Update, then delete, by a key whose column name needs quoting.
    conn.apply(
        schema,
        table,
        &info,
        &[Change::Update {
            key: key(&[(id, "2")]),
            set: vec![cell(label, "changed")],
        }],
    )
    .await
    .unwrap();
    conn.apply(
        schema,
        table,
        &info,
        &[Change::Delete {
            key: key(&[(id, "5")]),
        }],
    )
    .await
    .unwrap();

    // A sorted and filtered page over the awkward column names.
    let sort = [SortKey {
        column: "order".into(),
        descending: false,
    }];
    let page = conn
        .read_page(&PageRequest {
            schema,
            table,
            info: &info,
            columns: None,
            position: Position::First,
            limit: 10,
            filter: Some("\"order\" < 9"),
            sort: &sort,
        })
        .await
        .unwrap();
    let ids: Vec<_> = page
        .rows
        .iter()
        .map(|r| r[page.columns.iter().position(|c| c == id).unwrap()].clone())
        .collect();
    // order = 10 - id: ids 1 (9), 2 (8), 3 (7), 4 (6); the filter drops id 1, ascending puts id 4 first; id 5 is deleted.
    assert_eq!(
        ids,
        ["4", "3", "2"].map(|s| Some(s.to_string())),
        "{table}: {page:?}"
    );
    let changed = &page.rows[2][page.columns.iter().position(|c| c == label).unwrap()];
    assert_eq!(changed.as_deref(), Some("changed"));

    drop_table(conn, schema, table).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_awkward_names() {
    let Some(conn) = connect_or_skip(&postgres_profile()).await else {
        return;
    };
    let _ = conn
        .execute("CREATE SCHEMA IF NOT EXISTS \"My Schema\"", 10)
        .await;
    odd_names(&conn, "public", "Mixed Case \"Q\"", "Id Col", "Näme 日本").await;
    odd_names(&conn, "My Schema", "select", "group", "user").await;
    conn.execute("DROP SCHEMA IF EXISTS \"My Schema\" CASCADE", 10)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn cratedb_awkward_names() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    // CrateDB forbids spaces, quotes and a few symbols in a table or schema name (`Relation name ... is invalid`), but
    // takes capitals and unicode, and any of it in a column name. A schema is created with its first table.
    odd_names(&conn, "doc", "MixedCase_é日本", "Id Col", "Näme 日本").await;
    odd_names(&conn, "my_Schema", "select", "group", "user").await;
}

/// A key of two columns: paging, editing and deleting must name both.
async fn composite_key(conn: &Connection) {
    let schema = default_schema(conn);
    let table = "shapes_composite";
    drop_table(conn, schema, table).await;
    let q = format!("{}.{}", quote_ident(schema), quote_ident(table));
    conn.execute(
        &format!("CREATE TABLE {q} (a INT, b TEXT, note TEXT, PRIMARY KEY (a, b))"),
        60,
    )
    .await
    .unwrap();
    let info = conn.table_info(schema, table).await.unwrap();
    assert_eq!(info.primary_key, ["a", "b"], "{:?}", conn.dialect());
    assert_eq!(info.identity, Identity::PrimaryKey);

    // The same `a` with different `b` are different rows.
    let rows = [(1, "x"), (1, "y"), (2, "x"), (2, "y")];
    let inserts: Vec<Change> = rows
        .iter()
        .map(|(a, b)| Change::Insert {
            values: vec![cell("a", &a.to_string()), cell("b", b), cell("note", "n")],
        })
        .collect();
    conn.apply(schema, table, &info, &inserts).await.unwrap();

    conn.apply(
        schema,
        table,
        &info,
        &[Change::Update {
            key: key(&[("a", "1"), ("b", "y")]),
            set: vec![cell("note", "only this one")],
        }],
    )
    .await
    .unwrap();
    conn.apply(
        schema,
        table,
        &info,
        &[Change::Delete {
            key: key(&[("a", "2"), ("b", "x")]),
        }],
    )
    .await
    .unwrap();
    let r = conn
        .execute(&format!("SELECT a, b, note FROM {q} ORDER BY a, b"), 10)
        .await
        .unwrap();
    let got: Vec<(String, String, String)> = r
        .rows
        .iter()
        .map(|r| {
            (
                r[0].clone().unwrap(),
                r[1].clone().unwrap(),
                r[2].clone().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("1".into(), "x".into(), "n".into()),
            ("1".into(), "y".into(), "only this one".into()),
            ("2".into(), "y".into(), "n".into()),
        ],
        "{:?}",
        conn.dialect()
    );
    // Half a key never touches anything.
    let half = conn
        .apply(
            schema,
            table,
            &info,
            &[Change::Delete {
                key: key(&[("a", "1")]),
            }],
        )
        .await;
    assert!(half.is_err(), "a delete by half a key must be refused");
    drop_table(conn, schema, table).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn composite_keys_are_edited_and_deleted_whole() {
    for profile in [postgres_profile(), crate_profile()] {
        if let Some(conn) = connect_or_skip(&profile).await {
            composite_key(&conn).await;
        }
    }
}

/// A table with no key: PostgreSQL cannot name a row (read-only), CrateDB names it by `_id`. Either way an edit
/// must hit exactly the row asked for, or fail; never every row.
#[tokio::test(flavor = "multi_thread")]
async fn a_table_without_a_key_never_edits_every_row() {
    for profile in [postgres_profile(), crate_profile()] {
        let Some(conn) = connect_or_skip(&profile).await else {
            continue;
        };
        let schema = default_schema(&conn);
        let table = "shapes_nokey";
        drop_table(&conn, schema, table).await;
        let q = format!("{}.{}", quote_ident(schema), quote_ident(table));
        conn.execute(&format!("CREATE TABLE {q} (name TEXT, n INT)"), 60)
            .await
            .unwrap();
        conn.execute(
            &format!("INSERT INTO {q} (name, n) VALUES ('a', 1), ('a', 1), ('b', 2)"),
            10,
        )
        .await
        .unwrap();
        // CrateDB shows a plain INSERT after its next refresh (about a second); the app's own writes refresh at once.
        if conn.dialect() == Dialect::CrateDb {
            conn.execute(&format!("REFRESH TABLE {q}"), 10)
                .await
                .unwrap();
        }
        let info = conn.table_info(schema, table).await.unwrap();
        match conn.dialect() {
            Dialect::Postgres => {
                assert_eq!(info.identity, Identity::None);
                // The UI never offers it, but the layer under it must be safe by itself: no key, no statement.
                let attempt = conn
                    .apply(
                        schema,
                        table,
                        &info,
                        &[Change::Update {
                            key: RowKey::default(),
                            set: vec![cell("n", "99")],
                        }],
                    )
                    .await;
                assert!(attempt.is_err(), "an update without a key must be refused");
                let r = conn
                    .execute(&format!("SELECT count(*) FROM {q} WHERE n = 99"), 10)
                    .await
                    .unwrap();
                assert_eq!(r.rows[0][0].as_deref(), Some("0"), "nothing may change");
            }
            Dialect::CrateDb => {
                assert_eq!(info.identity, Identity::RowId);
                let page = conn.page(schema, table, &info, 0, 10).await.unwrap();
                assert_eq!(page.rows.len(), 3);
                assert_eq!(page.row_meta.len(), 3);
                // Two rows are identical in every column; their `_id` still tells them apart.
                let ids: std::collections::HashSet<_> = page
                    .row_meta
                    .iter()
                    .map(|m| m.row_id.clone().unwrap())
                    .collect();
                assert_eq!(ids.len(), 3, "{:?}", page.row_meta);
                let first = &page.row_meta[0];
                conn.apply(
                    schema,
                    table,
                    &info,
                    &[Change::Update {
                        key: RowKey {
                            columns: vec![],
                            row_id: first.row_id.clone(),
                            guard: first.seq_no.clone().zip(first.primary_term.clone()),
                        },
                        set: vec![cell("n", "99")],
                    }],
                )
                .await
                .unwrap();
                let r = conn
                    .execute(&format!("SELECT count(*) FROM {q} WHERE n = 99"), 10)
                    .await
                    .unwrap();
                assert_eq!(r.rows[0][0].as_deref(), Some("1"), "exactly one row");
            }
        }
        drop_table(&conn, schema, table).await;
    }
}

/// An empty table still has its columns, so the grid can show a header and accept a first row.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_table_still_has_its_columns() {
    for profile in [postgres_profile(), crate_profile()] {
        let Some(conn) = connect_or_skip(&profile).await else {
            continue;
        };
        let schema = default_schema(&conn);
        let table = "shapes_empty";
        drop_table(&conn, schema, table).await;
        let q = format!("{}.{}", quote_ident(schema), quote_ident(table));
        conn.execute(
            &format!("CREATE TABLE {q} (id INT PRIMARY KEY, v TEXT)"),
            60,
        )
        .await
        .unwrap();
        let info = conn.table_info(schema, table).await.unwrap();
        let page = conn.page(schema, table, &info, 0, 10).await.unwrap();
        assert!(page.rows.is_empty());
        assert_eq!(page.columns, ["id", "v"], "{:?}", conn.dialect());
        let last = conn
            .read_page(&PageRequest {
                schema,
                table,
                info: &info,
                columns: None,
                position: Position::Last,
                limit: 10,
                filter: None,
                sort: &[],
            })
            .await
            .unwrap();
        assert!(last.rows.is_empty());
        // Inserting into it works, so a user can start from nothing.
        conn.apply(
            schema,
            table,
            &info,
            &[Change::Insert {
                values: vec![cell("id", "1"), cell("v", "first")],
            }],
        )
        .await
        .unwrap();
        assert_eq!(
            conn.page(schema, table, &info, 0, 10)
                .await
                .unwrap()
                .rows
                .len(),
            1
        );
        drop_table(&conn, schema, table).await;
    }
}

/// Views (and materialized views) open and read; they are not tables, so what `information_schema` says about
/// columns must not break the page.
#[tokio::test(flavor = "multi_thread")]
async fn postgres_views_and_materialized_views_can_be_read() {
    let Some(conn) = connect_or_skip(&postgres_profile()).await else {
        return;
    };
    for sql in [
        "DROP MATERIALIZED VIEW IF EXISTS shapes_mv",
        "DROP VIEW IF EXISTS shapes_v",
        "DROP TABLE IF EXISTS shapes_base",
        "CREATE TABLE shapes_base (id INT PRIMARY KEY, v TEXT)",
        "INSERT INTO shapes_base VALUES (1, 'a'), (2, 'b')",
        "CREATE VIEW shapes_v AS SELECT id, upper(v) AS up FROM shapes_base",
        "CREATE MATERIALIZED VIEW shapes_mv AS SELECT id, v || '!' AS bang FROM shapes_base",
    ] {
        conn.execute(sql, 10)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e:#}"));
    }
    for (name, column) in [("shapes_v", "up"), ("shapes_mv", "bang")] {
        let mut info = conn.table_info("public", name).await.unwrap();
        // The app opens views as not writable, which drops row identity (see `worker::page`).
        info.identity = Identity::None;
        let page = conn.page("public", name, &info, 0, 10).await.unwrap();
        assert_eq!(page.rows.len(), 2, "{name}");
        assert!(
            page.columns.iter().any(|c| c == column),
            "{name}: {:?}",
            page.columns
        );
    }
    for sql in [
        "DROP MATERIALIZED VIEW shapes_mv",
        "DROP VIEW shapes_v",
        "DROP TABLE shapes_base",
    ] {
        conn.execute(sql, 10).await.unwrap();
    }
}

/// Values that are easy to get wrong: NULL against the empty string, whitespace, very long text, and text that looks
/// like SQL. Written and read back exactly.
#[tokio::test(flavor = "multi_thread")]
async fn nasty_text_values_survive_a_round_trip() {
    for profile in [postgres_profile(), crate_profile()] {
        let Some(conn) = connect_or_skip(&profile).await else {
            continue;
        };
        let schema = default_schema(&conn);
        let table = "shapes_text";
        drop_table(&conn, schema, table).await;
        let q = format!("{}.{}", quote_ident(schema), quote_ident(table));
        conn.execute(
            &format!("CREATE TABLE {q} (id INT PRIMARY KEY, v TEXT)"),
            60,
        )
        .await
        .unwrap();
        let info = conn.table_info(schema, table).await.unwrap();
        let long = "x".repeat(3000);
        let cases: Vec<(i32, Option<&str>)> = vec![
            (1, None),
            (2, Some("")),
            (3, Some(" ")),
            (4, Some("  leading and trailing  ")),
            (5, Some("'; DROP TABLE x; --")),
            (6, Some("\\")),
            (7, Some("line1\nline2\r\n\ttab")),
            (8, Some("NULL")),
            (9, Some(&long)),
            (10, Some("🙂 emoji and ünïcödé 日本語")),
            (11, Some("$$dollar$$ and %percent% and _under_")),
        ];
        let inserts: Vec<Change> = cases
            .iter()
            .map(|(id, v)| Change::Insert {
                values: vec![
                    cell("id", &id.to_string()),
                    ("v".into(), v.map(str::to_string)),
                ],
            })
            .collect();
        conn.apply(schema, table, &info, &inserts).await.unwrap();
        let page = conn.page(schema, table, &info, 0, 50).await.unwrap();
        assert_eq!(page.rows.len(), cases.len());
        for ((id, expected), row) in cases.iter().zip(&page.rows) {
            assert_eq!(
                row[1].as_deref(),
                *expected,
                "{:?} id {id}: NULL and '' and whitespace must stay what they were",
                conn.dialect()
            );
        }
        // And the table is still there: nothing in the values was executed.
        assert!(conn.table_info(schema, table).await.is_ok());
        drop_table(&conn, schema, table).await;
    }
}

/// PostgreSQL allows brackets in a column name; CrateDB uses them for object sub-columns and never has them in names.
#[tokio::test(flavor = "multi_thread")]
async fn postgres_columns_with_brackets_are_not_taken_for_sub_columns() {
    let Some(conn) = connect_or_skip(&postgres_profile()).await else {
        return;
    };
    drop_table(&conn, "public", "shapes_brackets").await;
    conn.execute(
        "CREATE TABLE shapes_brackets (id INT PRIMARY KEY, \"a[1]\" TEXT)",
        10,
    )
    .await
    .unwrap();
    let info = conn.table_info("public", "shapes_brackets").await.unwrap();
    assert_eq!(
        info.columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["id", "a[1]"]
    );
    conn.apply(
        "public",
        "shapes_brackets",
        &info,
        &[Change::Insert {
            values: vec![cell("id", "1"), cell("a[1]", "x")],
        }],
    )
    .await
    .unwrap();
    let page = conn
        .page("public", "shapes_brackets", &info, 0, 10)
        .await
        .unwrap();
    assert_eq!(page.columns, ["id", "a[1]"]);
    drop_table(&conn, "public", "shapes_brackets").await;
}

/// A CrateDB object column lists its sub-columns in the catalog; the grid must see one column, the object.
#[tokio::test(flavor = "multi_thread")]
async fn cratedb_object_sub_columns_are_not_columns() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    drop_table(&conn, "doc", "shapes_object").await;
    conn.execute(
        "CREATE TABLE doc.shapes_object (id INT PRIMARY KEY, o OBJECT(DYNAMIC) AS (a INT, b TEXT))",
        60,
    )
    .await
    .unwrap();
    let info = conn.table_info("doc", "shapes_object").await.unwrap();
    assert_eq!(
        info.columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["id", "o"],
        "{:?}",
        info.columns
    );
    drop_table(&conn, "doc", "shapes_object").await;
}

/// Columns the server fills in: a row inserted without them gets the default, an identity or a generated value, and
/// the catalog says which ones the grid must treat as read-only.
#[tokio::test(flavor = "multi_thread")]
async fn server_filled_columns_are_left_to_the_server() {
    for profile in [postgres_profile(), crate_profile()] {
        let Some(conn) = connect_or_skip(&profile).await else {
            continue;
        };
        let schema = default_schema(&conn);
        let table = "shapes_defaults";
        drop_table(&conn, schema, table).await;
        let q = format!("{}.{}", quote_ident(schema), quote_ident(table));
        let create = match conn.dialect() {
            Dialect::Postgres => format!(
                "CREATE TABLE {q} (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, label TEXT DEFAULT 'none', \
                 n INT DEFAULT 5, doubled INT GENERATED ALWAYS AS (n * 2) STORED, seq SERIAL)"
            ),
            Dialect::CrateDb => format!(
                "CREATE TABLE {q} (id INT PRIMARY KEY, label TEXT DEFAULT 'none', n INT DEFAULT 5, \
                 doubled INT GENERATED ALWAYS AS (n * 2))"
            ),
        };
        conn.execute(&create, 60).await.unwrap();
        let info = conn.table_info(schema, table).await.unwrap();
        let generated: Vec<_> = info
            .columns
            .iter()
            .filter(|c| c.generated)
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(
            generated,
            ["doubled"],
            "{:?}: {:?}",
            conn.dialect(),
            info.columns
        );

        // Only what the user typed is sent; the server does the rest.
        let values = match conn.dialect() {
            Dialect::Postgres => vec![cell("label", "typed")],
            Dialect::CrateDb => vec![cell("id", "1"), cell("label", "typed")],
        };
        conn.apply(schema, table, &info, &[Change::Insert { values }])
            .await
            .unwrap();
        let page = conn.page(schema, table, &info, 0, 10).await.unwrap();
        let col = |name: &str| page.columns.iter().position(|c| c == name).unwrap();
        let row = &page.rows[0];
        assert_eq!(row[col("id")].as_deref(), Some("1"), "{:?}", conn.dialect());
        assert_eq!(row[col("label")].as_deref(), Some("typed"));
        assert_eq!(row[col("n")].as_deref(), Some("5"), "the default applies");
        assert_eq!(
            row[col("doubled")].as_deref(),
            Some("10"),
            "the generated value is computed"
        );

        // Changing the input of a generated column moves it: it is read back, never written.
        conn.apply(
            schema,
            table,
            &info,
            &[Change::Update {
                key: key(&[("id", "1")]),
                set: vec![cell("n", "7")],
            }],
        )
        .await
        .unwrap();
        let page = conn.page(schema, table, &info, 0, 10).await.unwrap();
        assert_eq!(page.rows[0][col("doubled")].as_deref(), Some("14"));
        drop_table(&conn, schema, table).await;
    }
}
