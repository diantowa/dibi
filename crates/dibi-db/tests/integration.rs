//! Integration tests against live servers started by the local Docker setup.
//!
//! PostgreSQL: localhost:5434, user postgres, password dibi, database dibi.
//! CrateDB:    localhost:5433 (wire protocol), user crate, no password.

use dibi_db::{
    Change, Connection, Dialect, Identity, PageRequest, Position, Profile, RowKey, TableInfo,
    quote_ident,
};

fn postgres_profile() -> Profile {
    Profile {
        name: "local-postgres".into(),
        dialect: Dialect::Postgres,
        host: "localhost".into(),
        port: 5434,
        user: "postgres".into(),
        password: Some("dibi".into()),
        database: "dibi".into(),
        ..Default::default()
    }
}

fn crate_profile() -> Profile {
    Profile {
        name: "local-cratedb".into(),
        dialect: Dialect::CrateDb,
        host: "localhost".into(),
        port: 5433,
        user: "crate".into(),
        password: None,
        database: "crate".into(),
        ..Default::default()
    }
}

async fn connect_or_skip(profile: &Profile) -> Option<Connection> {
    match Connection::connect(profile).await {
        Ok(conn) => Some(conn),
        Err(error) => {
            // CI sets DIBI_REQUIRE_DB=1 so a missing server fails the run instead of passing silently.
            assert!(
                std::env::var_os("DIBI_REQUIRE_DB").is_none(),
                "{} is required but unreachable: {error:#}",
                profile.name
            );
            eprintln!("skipping {}: {error:#}", profile.name);
            None
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_discovers_schemas_and_tables() {
    let Some(conn) = connect_or_skip(&postgres_profile()).await else {
        return;
    };
    let schemas = conn.schemas().await.expect("schemas");
    assert!(
        schemas.contains(&"public".to_string()),
        "schemas: {schemas:?}"
    );
    assert!(!schemas.iter().any(|s| s.starts_with("pg_")));
    conn.tables("public").await.expect("tables");
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_pages_quoted_names_and_caps_rows() {
    let Some(conn) = connect_or_skip(&postgres_profile()).await else {
        return;
    };
    let table = "haya \"page\" test";
    let qualified = format!("public.{}", quote_ident(table));

    conn.execute(&format!("DROP TABLE IF EXISTS {qualified}"), 10)
        .await
        .unwrap();
    conn.execute(&format!("CREATE TABLE {qualified} (id INT, note TEXT)"), 10)
        .await
        .unwrap();
    let inserted = conn
        .execute(
            &format!("INSERT INTO {qualified} VALUES (1, 'one'), (2, NULL), (3, 'three')"),
            10,
        )
        .await
        .unwrap();
    assert_eq!(inserted.rows_affected, Some(3));

    let names = conn.tables("public").await.unwrap();
    assert!(names.contains(&table.to_string()), "tables: {names:?}");

    let page = conn
        .page("public", table, &TableInfo::default(), 0, 2)
        .await
        .unwrap();
    assert_eq!(page.columns, vec!["id".to_string(), "note".to_string()]);
    assert_eq!(page.rows.len(), 2);
    assert_eq!(page.rows[1][1], None, "NULL must stay NULL");

    let second = conn
        .page("public", table, &TableInfo::default(), 2, 2)
        .await
        .unwrap();
    assert_eq!(second.rows.len(), 1);
    assert_eq!(second.rows[0][1].as_deref(), Some("three"));

    let capped = conn
        .execute(&format!("SELECT * FROM {qualified}"), 1)
        .await
        .unwrap();
    assert_eq!(capped.rows.len(), 1);
    assert!(capped.truncated, "capped result must report truncation");

    conn.execute(&format!("DROP TABLE {qualified}"), 10)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_reports_sql_errors_without_dropping_connection() {
    let Some(conn) = connect_or_skip(&postgres_profile()).await else {
        return;
    };
    assert!(
        conn.execute("SELECT * FROM no_such_table_haya", 10)
            .await
            .is_err()
    );
    let ok = conn.execute("SELECT 1 AS one", 10).await.unwrap();
    assert_eq!(ok.rows[0][0].as_deref(), Some("1"));
}

#[tokio::test(flavor = "multi_thread")]
async fn cratedb_discovers_doc_schema_and_pages_a_table() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    assert_eq!(conn.dialect().default_schema(), "doc");

    conn.execute("DROP TABLE IF EXISTS doc.haya_test", 10)
        .await
        .unwrap();
    conn.execute("CREATE TABLE doc.haya_test (id INT, name TEXT)", 10)
        .await
        .unwrap();
    conn.execute(
        "INSERT INTO doc.haya_test (id, name) VALUES (1, 'a'), (2, 'b')",
        10,
    )
    .await
    .unwrap();
    conn.execute("REFRESH TABLE doc.haya_test", 10)
        .await
        .unwrap();

    let schemas = conn.schemas().await.unwrap();
    assert!(schemas.contains(&"doc".to_string()), "schemas: {schemas:?}");

    let tables = conn.tables("doc").await.unwrap();
    assert!(
        tables.contains(&"haya_test".to_string()),
        "tables: {tables:?}"
    );

    let page = conn
        .page("doc", "haya_test", &TableInfo::default(), 0, 200)
        .await
        .unwrap();
    assert_eq!(page.rows.len(), 2);

    conn.execute("DROP TABLE doc.haya_test", 10).await.unwrap();
}

// ---- Staged CRUD, same scenario against both servers ----

fn k(name: &str, v: &str) -> (String, Option<String>) {
    (name.to_string(), Some(v.to_string()))
}

fn key(name: &str, v: &str) -> RowKey {
    vec![k(name, v)].into()
}

async fn crud_round_trip(conn: &Connection, schema: &str, table: &str) {
    let q = format!("{}.{}", quote_ident(schema), quote_ident(table));
    conn.execute(&format!("DROP TABLE IF EXISTS {q}"), 10)
        .await
        .unwrap();
    conn.execute(
        &format!("CREATE TABLE {q} (id INT PRIMARY KEY, name TEXT)"),
        10,
    )
    .await
    .unwrap();
    let info = conn.table_info(schema, table).await.unwrap();
    assert_eq!(info.primary_key, vec!["id".to_string()]);
    assert_eq!(info.identity, Identity::PrimaryKey);

    // Insert, including a NULL, a quote and a value that needs escaping.
    let applied = conn
        .apply(
            schema,
            table,
            &info,
            &[
                Change::Insert {
                    values: vec![k("id", "1"), k("name", "o'neil")],
                },
                Change::Insert {
                    values: vec![k("id", "2"), ("name".into(), None)],
                },
                Change::Insert {
                    values: vec![k("id", "3"), k("name", "c")],
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(applied.statements, 3);
    assert_eq!(applied.rows_affected, 3);

    // Read-your-writes right after apply, with no manual refresh.
    let page = conn.page(schema, table, &info, 0, 10).await.unwrap();
    assert_eq!(page.rows.len(), 3, "rows must be visible right after apply");
    assert_eq!(page.columns, vec!["id".to_string(), "name".to_string()]);

    // Update by key: set one column to a value and another to NULL.
    for change in [
        Change::Update {
            key: key("id", "1"),
            set: vec![k("name", "renamed")],
        },
        Change::Update {
            key: key("id", "3"),
            set: vec![("name".into(), None)],
        },
    ] {
        conn.apply(schema, table, &info, &[change]).await.unwrap();
    }
    let r = conn
        .execute(&format!("SELECT id, name FROM {q} ORDER BY id"), 10)
        .await
        .unwrap();
    assert_eq!(r.rows[0][1].as_deref(), Some("renamed"));
    assert_eq!(r.rows[2][1], None);

    // Delete one.
    conn.apply(
        schema,
        table,
        &info,
        &[Change::Delete {
            key: key("id", "2"),
        }],
    )
    .await
    .unwrap();
    let r = conn
        .execute(&format!("SELECT id FROM {q} ORDER BY id"), 10)
        .await
        .unwrap();
    assert_eq!(r.rows.len(), 2);

    // Editing a row that no longer exists is an error, not a silent no-op.
    let stale = conn
        .apply(
            schema,
            table,
            &info,
            &[Change::Delete {
                key: key("id", "2"),
            }],
        )
        .await;
    assert!(stale.is_err(), "stale delete must fail");

    // A failing change in a batch: PostgreSQL rolls everything back, CrateDB keeps what ran.
    let failing = conn
        .apply(
            schema,
            table,
            &info,
            &[
                Change::Insert {
                    values: vec![k("id", "10"), k("name", "new")],
                },
                Change::Insert {
                    values: vec![k("id", "1"), k("name", "duplicate key")],
                },
            ],
        )
        .await;
    let error = format!("{:#}", failing.expect_err("duplicate key must fail"));
    assert!(
        error.contains("primary key") || error.contains("duplicate key"),
        "the server's own message must reach the caller: {error}"
    );
    let r = conn
        .execute(&format!("SELECT id FROM {q} WHERE id = 10"), 10)
        .await
        .unwrap();
    if conn.dialect().transactional() {
        assert_eq!(r.rows.len(), 0, "failed batch must roll back");
    } else {
        assert_eq!(
            r.rows.len(),
            1,
            "CrateDB has no transactions, earlier changes stay"
        );
    }

    conn.execute(&format!("DROP TABLE {q}"), 10).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn cratedb_crud_round_trip() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    crud_round_trip(&conn, "doc", "dibi_crud").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_crud_round_trip() {
    let Some(conn) = connect_or_skip(&postgres_profile()).await else {
        return;
    };
    crud_round_trip(&conn, "public", "dibi_crud").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cratedb_rejects_empty_insert_before_running_anything() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    conn.execute("DROP TABLE IF EXISTS doc.dibi_empty", 10)
        .await
        .unwrap();
    conn.execute(
        "CREATE TABLE doc.dibi_empty (id INT PRIMARY KEY, name TEXT)",
        10,
    )
    .await
    .unwrap();
    let info = conn.table_info("doc", "dibi_empty").await.unwrap();
    let err = conn
        .apply(
            "doc",
            "dibi_empty",
            &info,
            &[
                Change::Insert {
                    values: vec![k("id", "1"), k("name", "ok")],
                },
                Change::Insert { values: vec![] },
            ],
        )
        .await
        .expect_err("empty insert must be refused");
    assert!(format!("{err:#}").contains("no values"), "{err:#}");
    conn.execute("REFRESH TABLE doc.dibi_empty", 10)
        .await
        .unwrap();
    let r = conn
        .execute("SELECT count(*) FROM doc.dibi_empty", 10)
        .await
        .unwrap();
    assert_eq!(
        r.rows[0][0].as_deref(),
        Some("0"),
        "the valid insert must not have run either"
    );
    conn.execute("DROP TABLE doc.dibi_empty", 10).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn pages_ordered_by_primary_key_do_not_overlap() {
    for profile in [crate_profile(), postgres_profile()] {
        let Some(conn) = connect_or_skip(&profile).await else {
            continue;
        };
        let schema = conn.dialect().default_schema();
        let q = format!("{schema}.dibi_paging");
        conn.execute(&format!("DROP TABLE IF EXISTS {q}"), 10)
            .await
            .unwrap();
        conn.execute(
            &format!("CREATE TABLE {q} (id INT PRIMARY KEY, v TEXT)"),
            10,
        )
        .await
        .unwrap();
        // Insert out of order and in several statements so storage order differs from key order.
        for id in [5, 1, 4, 2, 3, 9, 7, 8, 6, 10] {
            conn.execute(&format!("INSERT INTO {q} VALUES ({id}, 'v{id}')"), 10)
                .await
                .unwrap();
        }
        conn.refresh(schema, "dibi_paging").await;
        let info = conn.table_info(schema, "dibi_paging").await.unwrap();
        let mut seen = Vec::new();
        for offset in (0..10).step_by(3) {
            let page = conn
                .page(schema, "dibi_paging", &info, offset, 3)
                .await
                .unwrap();
            seen.extend(page.rows.iter().map(|r| r[0].clone().unwrap()));
        }
        let expected: Vec<String> = (1..=10).map(|i| i.to_string()).collect();
        assert_eq!(
            seen, expected,
            "{}: pages must cover every row once, in key order",
            profile.name
        );
        conn.execute(&format!("DROP TABLE {q}"), 10).await.unwrap();
    }
}

// ---- CrateDB specifics, from docs/cratedb.md ----

#[tokio::test(flavor = "multi_thread")]
async fn cratedb_schema_list_hides_system_schemas() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    let schemas = conn.schemas().await.unwrap();
    for hidden in ["pg_catalog", "information_schema", "sys", "blob"] {
        assert!(
            !schemas.contains(&hidden.to_string()),
            "{hidden} must be hidden: {schemas:?}"
        );
    }
    assert!(schemas.contains(&"doc".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn cratedb_table_info_knows_which_columns_are_immutable() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    conn.execute("DROP TABLE IF EXISTS doc.dibi_meta", 10)
        .await
        .unwrap();
    conn.execute(
        "CREATE TABLE doc.dibi_meta (id INT, tenant TEXT, name TEXT, o OBJECT AS (a INT), \
         tags ARRAY(TEXT), loc GEO_POINT, g TEXT GENERATED ALWAYS AS upper(name), p INT, \
         PRIMARY KEY (id, tenant, p)) CLUSTERED BY (tenant) PARTITIONED BY (p)",
        10,
    )
    .await
    .unwrap();
    let info = conn.table_info("doc", "dibi_meta").await.unwrap();
    let names: Vec<&str> = info.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        ["id", "tenant", "name", "o", "tags", "loc", "g", "p"],
        "object sub-columns must not appear as columns"
    );
    assert_eq!(info.primary_key, ["id", "tenant", "p"]);
    assert_eq!(info.clustered_by.as_deref(), Some("tenant"));
    assert_eq!(info.partitioned_by, ["p"]);
    assert_eq!(info.identity, Identity::PrimaryKey);
    for locked in ["id", "tenant", "p", "g"] {
        assert!(info.immutable(locked), "{locked} cannot be updated");
    }
    for free in ["name", "o", "tags", "loc"] {
        assert!(!info.immutable(free), "{free} can be updated");
    }
    assert!(info.generated("g"));
    assert!(info.lossy_text("tags"));
    conn.execute("DROP TABLE doc.dibi_meta", 10).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn cratedb_rows_without_a_primary_key_are_edited_by_id() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    conn.execute("DROP TABLE IF EXISTS doc.dibi_nopk", 10)
        .await
        .unwrap();
    conn.execute("CREATE TABLE doc.dibi_nopk (a INT, b TEXT)", 10)
        .await
        .unwrap();
    let info = conn.table_info("doc", "dibi_nopk").await.unwrap();
    assert_eq!(info.identity, Identity::RowId);

    // Two identical rows: only `_id` can tell them apart.
    conn.apply(
        "doc",
        "dibi_nopk",
        &info,
        &[
            Change::Insert {
                values: vec![k("a", "1"), k("b", "same")],
            },
            Change::Insert {
                values: vec![k("a", "1"), k("b", "same")],
            },
        ],
    )
    .await
    .unwrap();
    let page = conn.page("doc", "dibi_nopk", &info, 0, 10).await.unwrap();
    assert_eq!(
        page.columns,
        ["a", "b"],
        "hidden columns must not leak into the grid"
    );
    assert_eq!(page.row_meta.len(), 2);
    let meta = page.row_meta[0].clone();
    assert!(
        meta.row_id.as_deref().is_some_and(|id| !id.is_empty()),
        "{meta:?}"
    );

    let row_key = RowKey {
        columns: vec![],
        row_id: meta.row_id.clone(),
        guard: meta.seq_no.clone().zip(meta.primary_term.clone()),
    };
    conn.apply(
        "doc",
        "dibi_nopk",
        &info,
        &[Change::Update {
            key: row_key.clone(),
            set: vec![k("b", "changed")],
        }],
    )
    .await
    .unwrap();
    let r = conn
        .execute("SELECT b FROM doc.dibi_nopk ORDER BY b", 10)
        .await
        .unwrap();
    assert_eq!(
        r.rows,
        vec![vec![Some("changed".into())], vec![Some("same".into())]]
    );

    // The same token again is stale: the row's version moved on.
    let stale = conn
        .apply(
            "doc",
            "dibi_nopk",
            &info,
            &[Change::Update {
                key: row_key,
                set: vec![k("b", "again")],
            }],
        )
        .await;
    assert!(stale.is_err(), "a used version token must be refused");
    conn.execute("DROP TABLE doc.dibi_nopk", 10).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn cratedb_refuses_an_edit_when_someone_else_changed_the_row() {
    let (Some(mine), Some(theirs)) = (
        connect_or_skip(&crate_profile()).await,
        connect_or_skip(&crate_profile()).await,
    ) else {
        return;
    };
    mine.execute("DROP TABLE IF EXISTS doc.dibi_occ", 10)
        .await
        .unwrap();
    mine.execute("CREATE TABLE doc.dibi_occ (id INT PRIMARY KEY, v TEXT)", 10)
        .await
        .unwrap();
    let info = mine.table_info("doc", "dibi_occ").await.unwrap();
    mine.apply(
        "doc",
        "dibi_occ",
        &info,
        &[Change::Insert {
            values: vec![k("id", "1"), k("v", "orig")],
        }],
    )
    .await
    .unwrap();

    // I read the row (and its version) ...
    let page = mine.page("doc", "dibi_occ", &info, 0, 10).await.unwrap();
    let meta = page.row_meta[0].clone();
    let mine_key = RowKey {
        columns: vec![k("id", "1")],
        row_id: None,
        guard: meta.seq_no.zip(meta.primary_term),
    };
    // ... someone else changes it ...
    theirs
        .execute("UPDATE doc.dibi_occ SET v = 'theirs' WHERE id = 1", 10)
        .await
        .unwrap();
    // ... so my edit must not silently overwrite theirs.
    let result = mine
        .apply(
            "doc",
            "dibi_occ",
            &info,
            &[Change::Update {
                key: mine_key,
                set: vec![k("v", "mine")],
            }],
        )
        .await;
    let error = format!("{:#}", result.expect_err("stale edit must be refused"));
    assert!(error.contains("someone else"), "{error}");
    let r = mine
        .execute("SELECT v FROM doc.dibi_occ WHERE id = 1", 10)
        .await
        .unwrap();
    assert_eq!(r.rows[0][0].as_deref(), Some("theirs"));
    mine.execute("DROP TABLE doc.dibi_occ", 10).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn cratedb_writes_geo_point_and_array_cells_from_their_display_text() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    conn.execute("DROP TABLE IF EXISTS doc.dibi_types", 10)
        .await
        .unwrap();
    conn.execute(
        "CREATE TABLE doc.dibi_types (id INT PRIMARY KEY, loc GEO_POINT, tags ARRAY(TEXT), \
         nums ARRAY(INT), o OBJECT(DYNAMIC), ts TIMESTAMP WITH TIME ZONE, ok BOOLEAN)",
        10,
    )
    .await
    .unwrap();
    let info = conn.table_info("doc", "dibi_types").await.unwrap();
    // The display form of each type, as the grid shows it and the user would type it back.
    conn.apply(
        "doc",
        "dibi_types",
        &info,
        &[Change::Insert {
            values: vec![
                k("id", "1"),
                k("loc", "(10.5,20.5)"),
                k("tags", r#"{"a","b c",NULL}"#),
                k("nums", r#"{"1","2"}"#),
                k("o", r#"{"a": 1, "b": "x"}"#),
                k("ts", "2024-05-06 12:53:20.000+00"),
                k("ok", "t"),
            ],
        }],
    )
    .await
    .unwrap();
    let r = conn
        .execute(
            "SELECT tags, nums, o['b'], ts, ok, distance(loc, 'POINT (10.5 20.5)') < 1 FROM doc.dibi_types",
            10,
        )
        .await
        .unwrap();
    let row = &r.rows[0];
    assert_eq!(row[0].as_deref(), Some(r#"{"a","b c",NULL}"#));
    assert_eq!(row[1].as_deref(), Some(r#"{"1","2"}"#));
    assert_eq!(row[2].as_deref(), Some("x"));
    assert_eq!(row[3].as_deref(), Some("2024-05-06 12:53:20.000+00"));
    assert_eq!(row[4].as_deref(), Some("t"));
    assert_eq!(
        row[5].as_deref(),
        Some("t"),
        "the point must land where it was typed"
    );

    // And an update of a geo_point cell.
    conn.apply(
        "doc",
        "dibi_types",
        &info,
        &[Change::Update {
            key: key("id", "1"),
            set: vec![k("loc", "[1, 2]")],
        }],
    )
    .await
    .unwrap();
    let r = conn
        .execute(
            "SELECT distance(loc, 'POINT (1 2)') < 1 FROM doc.dibi_types",
            10,
        )
        .await
        .unwrap();
    assert_eq!(r.rows[0][0].as_deref(), Some("t"));
    conn.execute("DROP TABLE doc.dibi_types", 10).await.unwrap();
}

// ---- Huge results: stop the server instead of downloading everything ----

#[tokio::test(flavor = "multi_thread")]
async fn capped_select_stops_the_server_instead_of_draining_it() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    // 200 million rows would take minutes to stream; a capped result must come back in moments.
    let started = std::time::Instant::now();
    let r = conn
        .execute("SELECT * FROM generate_series(1, 200000000)", 1_000)
        .await
        .unwrap();
    let took = started.elapsed();
    assert_eq!(r.rows.len(), 1_000);
    assert!(r.truncated);
    assert!(
        took.as_secs() < 20,
        "capped result took {took:?}: the rest was probably drained"
    );

    // The connection is still good for the next statement, and the cancel did not leak into it.
    for _ in 0..5 {
        let ok = conn.execute("SELECT 1 AS one", 10).await.unwrap();
        assert_eq!(ok.rows[0][0].as_deref(), Some("1"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_capped_write_is_never_cancelled_half_way() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    conn.execute("DROP TABLE IF EXISTS doc.dibi_bulk", 10)
        .await
        .unwrap();
    conn.execute("CREATE TABLE doc.dibi_bulk (id INT PRIMARY KEY)", 10)
        .await
        .unwrap();
    // RETURNING makes this statement produce rows, so the cap is hit. It must still run to the end.
    let r = conn
        .execute(
            "INSERT INTO doc.dibi_bulk SELECT g FROM generate_series(1, 20000) AS t(g) RETURNING id",
            100,
        )
        .await
        .unwrap();
    assert_eq!(r.rows.len(), 100);
    conn.execute("REFRESH TABLE doc.dibi_bulk", 10)
        .await
        .unwrap();
    let n = conn
        .execute("SELECT count(*) FROM doc.dibi_bulk", 10)
        .await
        .unwrap();
    assert_eq!(
        n.rows[0][0].as_deref(),
        Some("20000"),
        "the write must not be cut short"
    );
    conn.execute("DROP TABLE doc.dibi_bulk", 10).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn very_long_cells_are_cut_and_reported() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    let r = conn
        .execute("SELECT repeat('é', 10000) AS big, 'small' AS s", 10)
        .await
        .unwrap();
    let big = r.rows[0][0].as_deref().unwrap();
    assert!(big.len() <= dibi_db::CELL_CAP, "{} bytes", big.len());
    assert!(big.chars().all(|c| c == 'é'), "must not split a character");
    assert!(r.clipped.contains(&(0, 0)));
    assert!(!r.clipped.contains(&(0, 1)));
    assert_eq!(r.rows[0][1].as_deref(), Some("small"));
}

// ---- Keyset paging ----

async fn read(
    conn: &Connection,
    schema: &str,
    table: &str,
    info: &TableInfo,
    columns: Option<&[String]>,
    position: Position,
    limit: u64,
) -> dibi_db::QueryResult {
    conn.read_page(&PageRequest {
        schema,
        table,
        info,
        columns,
        position,
        limit,
        filter: None,
        sort: &[],
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn keyset_paging_walks_a_compound_key_both_ways() {
    for profile in [crate_profile(), postgres_profile()] {
        let Some(conn) = connect_or_skip(&profile).await else {
            continue;
        };
        let schema = conn.dialect().default_schema();
        let q = format!("{schema}.dibi_keyset");
        conn.execute(&format!("DROP TABLE IF EXISTS {q}"), 10)
            .await
            .unwrap();
        conn.execute(
            &format!("CREATE TABLE {q} (a INT, b TEXT, v TEXT, extra TEXT, PRIMARY KEY (a, b))"),
            10,
        )
        .await
        .unwrap();
        // 3 groups x 4 letters = 12 rows, inserted out of order; keys include a quote character.
        for a in [2, 3, 1] {
            for b in ["d", "b'q", "a", "c"] {
                conn.execute(
                    &format!(
                        "INSERT INTO {q} VALUES ({a}, '{}', 'v', 'x')",
                        b.replace('\'', "''")
                    ),
                    10,
                )
                .await
                .unwrap();
            }
        }
        conn.refresh(schema, "dibi_keyset").await;
        let info = conn.table_info(schema, "dibi_keyset").await.unwrap();

        let key_of = |r: &dibi_db::QueryResult, row: usize| {
            vec![r.rows[row][0].clone(), r.rows[row][1].clone()]
        };
        let ids = |r: &dibi_db::QueryResult| -> Vec<String> {
            r.rows
                .iter()
                .map(|x| format!("{}{}", x[0].as_deref().unwrap(), x[1].as_deref().unwrap()))
                .collect()
        };

        // Forward over the whole table, 5 rows at a time.
        let mut all = Vec::new();
        let mut page = read(
            &conn,
            schema,
            "dibi_keyset",
            &info,
            None,
            Position::First,
            5,
        )
        .await;
        loop {
            all.extend(ids(&page));
            if page.rows.len() < 5 {
                break;
            }
            let next = Position::After(key_of(&page, page.rows.len() - 1));
            page = read(&conn, schema, "dibi_keyset", &info, None, next, 5).await;
        }
        let expected = [
            "1a", "1b'q", "1c", "1d", "2a", "2b'q", "2c", "2d", "3a", "3b'q", "3c", "3d",
        ];
        assert_eq!(
            all, expected,
            "{}: forward walk must visit every row once, in key order",
            profile.name
        );

        // Last page, then backwards.
        let last = read(&conn, schema, "dibi_keyset", &info, None, Position::Last, 5).await;
        assert_eq!(
            ids(&last),
            &expected[7..],
            "{}: last page is ascending",
            profile.name
        );
        let before = read(
            &conn,
            schema,
            "dibi_keyset",
            &info,
            None,
            Position::Before(key_of(&last, 0)),
            5,
        )
        .await;
        assert_eq!(
            ids(&before),
            &expected[2..7],
            "{}: the page before, ascending",
            profile.name
        );

        // Reading few columns still returns the key columns, in front.
        let some = read(
            &conn,
            schema,
            "dibi_keyset",
            &info,
            Some(&["v".to_string()]),
            Position::First,
            2,
        )
        .await;
        assert_eq!(some.columns, ["a", "b", "v"], "{}", profile.name);
        conn.execute(&format!("DROP TABLE {q}"), 10).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tables_without_a_key_refuse_keyset_positions() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    conn.execute("DROP TABLE IF EXISTS doc.dibi_nokey", 10)
        .await
        .unwrap();
    conn.execute("CREATE TABLE doc.dibi_nokey (a INT)", 10)
        .await
        .unwrap();
    let info = conn.table_info("doc", "dibi_nokey").await.unwrap();
    let request = |position| PageRequest {
        schema: "doc",
        table: "dibi_nokey",
        info: &info,
        columns: None,
        position,
        limit: 10,
        filter: None,
        sort: &[],
    };
    // The start of the table needs no key; a place inside it, or the end, has no order to be found by.
    assert!(conn.read_page(&request(Position::First)).await.is_ok());
    assert!(conn.read_page(&request(Position::Offset(5))).await.is_ok());
    assert!(
        conn.read_page(&request(Position::After(vec![Some("1".into())])))
            .await
            .is_err()
    );
    assert!(conn.read_page(&request(Position::Last)).await.is_err());
    conn.execute("DROP TABLE doc.dibi_nokey", 10).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn row_count_is_exact_on_cratedb() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    conn.execute("DROP TABLE IF EXISTS doc.dibi_count", 10)
        .await
        .unwrap();
    conn.execute("CREATE TABLE doc.dibi_count (a INT PRIMARY KEY)", 10)
        .await
        .unwrap();
    conn.execute(
        "INSERT INTO doc.dibi_count SELECT g FROM generate_series(1, 321) AS t(g)",
        10,
    )
    .await
    .unwrap();
    conn.refresh("doc", "dibi_count").await;
    assert_eq!(
        conn.row_count("doc", "dibi_count", None).await.unwrap(),
        (321, true)
    );
    conn.execute("DROP TABLE doc.dibi_count", 10).await.unwrap();
}

// ---- Sort and filter ----

#[tokio::test(flavor = "multi_thread")]
async fn sorted_and_filtered_pages_match_the_server_on_both_engines() {
    for profile in [crate_profile(), postgres_profile()] {
        let Some(conn) = connect_or_skip(&profile).await else {
            continue;
        };
        let schema = conn.dialect().default_schema();
        let q = format!("{schema}.dibi_sort");
        conn.execute(&format!("DROP TABLE IF EXISTS {q}"), 10)
            .await
            .unwrap();
        conn.execute(
            &format!("CREATE TABLE {q} (id INT PRIMARY KEY, grp TEXT, score INT)"),
            10,
        )
        .await
        .unwrap();
        // 60 rows; many share a score so the primary-key tie-break matters.
        for id in 1..=60 {
            conn.execute(
                &format!(
                    "INSERT INTO {q} VALUES ({id}, 'g{}', {})",
                    id % 3,
                    (id * 7) % 5
                ),
                10,
            )
            .await
            .unwrap();
        }
        conn.refresh(schema, "dibi_sort").await;
        let info = conn.table_info(schema, "dibi_sort").await.unwrap();
        let ids = |r: &dibi_db::QueryResult| -> Vec<i32> {
            r.rows
                .iter()
                .map(|x| x[0].as_deref().unwrap().parse().unwrap())
                .collect()
        };
        let page =
            |position: Position, filter: Option<&'static str>, sort: Vec<dibi_db::SortKey>| {
                let conn = &conn;
                let info = &info;
                async move {
                    conn.read_page(&PageRequest {
                        schema,
                        table: "dibi_sort",
                        info,
                        columns: None,
                        position,
                        limit: 10,
                        filter,
                        sort: &sort,
                    })
                    .await
                }
            };
        let by_score_desc = vec![dibi_db::SortKey {
            column: "score".into(),
            descending: true,
        }];

        // The server is the reference: ask it the same thing in plain SQL.
        let reference = conn
            .execute(
                &format!("SELECT id FROM {q} ORDER BY score DESC, id LIMIT 10 OFFSET 10"),
                100,
            )
            .await
            .unwrap();
        let second = page(Position::Offset(10), None, by_score_desc.clone())
            .await
            .unwrap();
        assert_eq!(
            ids(&second),
            ids(&reference),
            "{}: sorted second page",
            profile.name
        );

        // The last sorted page is the end of that order, shown in the same order as the others.
        let last = page(Position::Last, None, by_score_desc.clone())
            .await
            .unwrap();
        let tail = conn
            .execute(
                &format!("SELECT id FROM {q} ORDER BY score DESC, id LIMIT 10 OFFSET 50"),
                100,
            )
            .await
            .unwrap();
        assert_eq!(ids(&last), ids(&tail), "{}: last sorted page", profile.name);

        // A filter with keyset paging: only matching rows, still walking by key.
        let first = page(Position::First, Some("grp = 'g1'"), vec![])
            .await
            .unwrap();
        assert_eq!(first.rows.len(), 10);
        assert!(first.rows.iter().all(|r| r[1].as_deref() == Some("g1")));
        let key = vec![first.rows[9][0].clone()];
        let next = page(Position::After(key), Some("grp = 'g1'"), vec![])
            .await
            .unwrap();
        assert!(
            next.rows.iter().all(|r| r[1].as_deref() == Some("g1")),
            "{}",
            profile.name
        );
        assert_eq!(
            ids(&next)[0],
            ids(&first)[9] + 3,
            "{}: next matching row after the key",
            profile.name
        );

        // Filter and sort together.
        let both = page(Position::First, Some("score >= 3"), by_score_desc.clone())
            .await
            .unwrap();
        assert!(
            both.rows
                .iter()
                .all(|r| r[2].as_deref().unwrap().parse::<i32>().unwrap() >= 3)
        );

        // Counting with a filter (exact on CrateDB; PostgreSQL does not count a filtered table).
        match conn
            .row_count(schema, "dibi_sort", Some("grp = 'g1'"))
            .await
        {
            Ok((n, exact)) => assert_eq!((n, exact), (20, true), "{}", profile.name),
            Err(e) => assert!(conn.dialect() == Dialect::Postgres, "{e:#}"),
        }

        // Things that must not run: another statement, an unknown sort column, keyset on a sorted page.
        assert!(
            page(Position::First, Some("1 = 1; DROP TABLE x"), vec![])
                .await
                .is_err()
        );
        let unknown = vec![dibi_db::SortKey {
            column: "nope".into(),
            descending: false,
        }];
        assert!(page(Position::First, None, unknown).await.is_err());
        assert!(
            page(Position::After(vec![Some("1".into())]), None, by_score_desc)
                .await
                .is_err()
        );
        let still_there = conn
            .execute(&format!("SELECT count(*) FROM {q}"), 1)
            .await
            .unwrap();
        assert_eq!(still_there.rows[0][0].as_deref(), Some("60"));
        conn.execute(&format!("DROP TABLE {q}"), 10).await.unwrap();
    }
}

// ---- Load more: server-side cursors ----

#[tokio::test(flavor = "multi_thread")]
async fn a_cursor_continues_where_it_stopped_on_both_engines() {
    for profile in [crate_profile(), postgres_profile()] {
        let Some(conn) = connect_or_skip(&profile).await else {
            continue;
        };
        let sql = "SELECT g FROM generate_series(1, 1000) AS t(g) ORDER BY g";
        let mut all: Vec<i64> = Vec::new();
        let first = conn.open_cursor(sql, 300).await.unwrap();
        assert_eq!(first.columns, ["g"], "{}", profile.name);
        all.extend(
            first
                .rows
                .iter()
                .map(|r| r[0].as_deref().unwrap().parse::<i64>().unwrap()),
        );
        loop {
            let more = conn.fetch_more(300).await.unwrap();
            all.extend(
                more.rows
                    .iter()
                    .map(|r| r[0].as_deref().unwrap().parse::<i64>().unwrap()),
            );
            if more.rows.len() < 300 {
                break;
            }
        }
        assert_eq!(
            all,
            (1..=1000).collect::<Vec<_>>(),
            "{}: every row once, in order",
            profile.name
        );
        assert_eq!(
            conn.fetch_more(300).await.unwrap().rows.len(),
            0,
            "{}: finished",
            profile.name
        );
        conn.close_cursor().await;

        // The connection is normal afterwards, including a write batch (PostgreSQL ran the cursor in a transaction).
        let ok = conn.execute("SELECT 1 AS one", 10).await.unwrap();
        assert_eq!(ok.rows[0][0].as_deref(), Some("1"), "{}", profile.name);

        // Any other statement closes an open cursor, so nothing runs inside its transaction.
        conn.open_cursor(sql, 10).await.unwrap();
        let ok = conn.execute("SELECT 2 AS two", 10).await.unwrap();
        assert_eq!(ok.rows[0][0].as_deref(), Some("2"), "{}", profile.name);
        assert!(
            conn.fetch_more(10).await.is_err(),
            "{}: the cursor was closed by the next statement",
            profile.name
        );

        // Only reads can be paged; a bad statement reports the server's error and leaves the connection usable.
        assert!(conn.open_cursor("DELETE FROM nothing", 10).await.is_err());
        let bad = conn
            .open_cursor("SELECT * FROM no_such_table_dibi", 10)
            .await;
        assert!(bad.is_err(), "{}", profile.name);
        let ok = conn.execute("SELECT 3 AS three", 10).await.unwrap();
        assert_eq!(ok.rows[0][0].as_deref(), Some("3"), "{}", profile.name);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cursor_over_a_huge_result_answers_at_once() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    // 200 million rows: only the part that is fetched may be produced.
    let started = std::time::Instant::now();
    let first = conn
        .open_cursor("SELECT * FROM generate_series(1, 200000000)", 500)
        .await
        .unwrap();
    assert_eq!(first.rows.len(), 500);
    let more = conn.fetch_more(500).await.unwrap();
    assert_eq!(more.rows.len(), 500);
    assert!(
        started.elapsed().as_secs() < 10,
        "took {:?}",
        started.elapsed()
    );
    conn.close_cursor().await;
}

// ---- Connection settings: TLS, read-only, bootstrap ----
//
// Needs a PostgreSQL with `ssl = on` on port 5435 (password dibi, database dibi) and its certificate chain in
// /tmp/pgtls (ca.crt signs server.crt; SAN: localhost, 127.0.0.1). See docs/connections.md for the docker command.

/// A statement that never ends on its own and streams rows from the start (a `FROM generate_series(...)`
/// on PostgreSQL would first collect every row). Only a working cancel lets it return.
const ENDLESS: &str =
    "WITH RECURSIVE t(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM t) SELECT n FROM t";

fn tls_profile(ssl: dibi_db::SslMode) -> Profile {
    Profile {
        name: "tls-postgres".into(),
        dialect: Dialect::Postgres,
        host: "localhost".into(),
        port: 5435,
        user: "postgres".into(),
        password: Some("dibi".into()),
        database: "dibi".into(),
        ssl,
        ..Default::default()
    }
}

async fn is_ssl(conn: &Connection) -> bool {
    let r = conn
        .execute(
            "SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
            1,
        )
        .await
        .unwrap();
    r.rows[0][0].as_deref() == Some("t")
}

#[tokio::test(flavor = "multi_thread")]
async fn every_ssl_mode_does_what_its_name_says() {
    use dibi_db::SslMode::*;
    let Some(conn) = connect_or_skip(&tls_profile(Require)).await else {
        return;
    };
    assert!(is_ssl(&conn).await, "require must encrypt");
    assert!(conn.is_encrypted());

    let prefer = Connection::connect(&tls_profile(Prefer)).await.unwrap();
    assert!(
        is_ssl(&prefer).await,
        "prefer uses TLS when the server offers it"
    );

    // `prefer` against a server without TLS works, and must not claim to be encrypted.
    let mut plain_server = crate_profile();
    plain_server.ssl = Prefer;
    if let Ok(crate_conn) = Connection::connect(&plain_server).await {
        assert!(
            !crate_conn.is_encrypted(),
            "CrateDB here has no TLS, so prefer must fall back to plain"
        );
        assert_eq!(
            crate_conn.execute("SELECT 1", 1).await.unwrap().rows.len(),
            1
        );
    }

    let disable = Connection::connect(&tls_profile(Disable)).await.unwrap();
    assert!(!is_ssl(&disable).await, "disable must not use TLS");
    assert!(!disable.is_encrypted());

    // verify-full: a self-signed certificate is refused unless its CA is given.
    let refused = Connection::connect(&tls_profile(VerifyFull)).await;
    assert!(refused.is_err(), "an untrusted certificate must be refused");
    let mut trusted = tls_profile(VerifyFull);
    trusted.ca_file = Some("/tmp/pgtls/ca.crt".into());
    let ok = Connection::connect(&trusted).await.unwrap();
    assert!(is_ssl(&ok).await);
    // ... and the host name must match the certificate.
    let mut wrong_host = trusted.clone();
    wrong_host.host = "127.0.0.2".into();
    assert!(
        Connection::connect(&wrong_host).await.is_err(),
        "a host that is not in the certificate must be refused"
    );

    // A wrong password is a clear error, not a hang.
    let mut bad = tls_profile(Require);
    bad.password = Some("wrong".into());
    let err = format!(
        "{:#}",
        Connection::connect(&bad).await.err().expect("must fail")
    );
    assert!(err.to_lowercase().contains("password"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_works_over_tls() {
    let Some(conn) = connect_or_skip(&tls_profile(dibi_db::SslMode::Require)).await else {
        return;
    };
    // A capped read cancels the statement on the server through a second, also encrypted, connection.
    let started = std::time::Instant::now();
    let r = conn.execute(ENDLESS, 100).await.unwrap();
    assert_eq!(r.rows.len(), 100);
    assert!(
        started.elapsed().as_secs() < 20,
        "took {:?}",
        started.elapsed()
    );
    assert_eq!(
        conn.execute("SELECT 1", 1).await.unwrap().rows[0][0].as_deref(),
        Some("1")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_connection_refuses_writes_on_postgres() {
    let mut profile = postgres_profile();
    profile.read_only = true;
    let Some(conn) = connect_or_skip(&profile).await else {
        return;
    };
    assert_eq!(conn.execute("SELECT 1", 1).await.unwrap().rows.len(), 1);
    let err = conn
        .execute("CREATE TABLE dibi_must_not_exist (a INT)", 1)
        .await
        .expect_err("a read-only session must refuse DDL");
    assert!(
        format!("{err:#}").to_lowercase().contains("read-only"),
        "{err:#}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn bootstrap_commands_run_after_connecting() {
    let mut profile = postgres_profile();
    profile.bootstrap = vec![
        "SET search_path TO pg_catalog".into(),
        "SET application_name = 'dibi_boot'".into(),
    ];
    let Some(conn) = connect_or_skip(&profile).await else {
        return;
    };
    let r = conn.execute("SHOW search_path", 1).await.unwrap();
    assert_eq!(r.rows[0][0].as_deref(), Some("pg_catalog"));
    let r = conn.execute("SHOW application_name", 1).await.unwrap();
    assert_eq!(r.rows[0][0].as_deref(), Some("dibi_boot"));

    // A failing bootstrap command stops the connection and says which one.
    profile.bootstrap = vec![
        "SET search_path TO pg_catalog".into(),
        "THIS IS NOT SQL".into(),
    ];
    let err = format!(
        "{:#}",
        Connection::connect(&profile)
            .await
            .err()
            .expect("must fail")
    );
    assert!(
        err.contains("bootstrap command 2") && err.contains("THIS IS NOT SQL"),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_version_is_reported_for_the_test_button() {
    for profile in [crate_profile(), postgres_profile()] {
        let Some(conn) = connect_or_skip(&profile).await else {
            continue;
        };
        let v = conn.server_version().await.unwrap();
        assert!(!v.is_empty(), "{}", profile.name);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_works_on_plain_postgres_too() {
    let Some(conn) = connect_or_skip(&postgres_profile()).await else {
        return;
    };
    let r = conn.execute(ENDLESS, 100).await.unwrap();
    assert_eq!(r.rows.len(), 100);
    assert!(r.truncated);
    assert_eq!(
        conn.execute("SELECT 1", 1).await.unwrap().rows[0][0].as_deref(),
        Some("1")
    );
}
// ---- The sidebar: what each driver says its tree looks like ----

#[tokio::test(flavor = "multi_thread")]
async fn each_driver_describes_its_own_tree() {
    let drivers = dibi_db::drivers();
    let ids: Vec<_> = drivers.iter().map(|d| d.id()).collect();
    assert_eq!(ids, ["postgres", "cratedb"]);
    for d in &drivers {
        let kinds: Vec<_> = d.explorer().kinds.iter().map(|k| k.id).collect();
        assert!(
            kinds.contains(&"tables") && kinds.contains(&"functions"),
            "{}: {kinds:?}",
            d.id()
        );
        // Rows can be browsed for tables; a function is read, not browsed.
        assert_eq!(d.kind("tables").unwrap().open, dibi_db::Open::Rows);
        assert_eq!(d.kind("functions").unwrap().open, dibi_db::Open::Definition);
        assert!(d.kind("nonsense").is_none());
        assert!(dibi_db::for_dialect(d.dialect()).is_some_and(|x| x.id() == d.id()));
    }
    // They differ where the servers differ: CrateDB has foreign tables listed apart, PostgreSQL does not.
    let crate_kinds: Vec<_> = dibi_db::driver_by_id("cratedb")
        .unwrap()
        .explorer()
        .kinds
        .iter()
        .map(|k| k.id)
        .collect();
    let pg_kinds: Vec<_> = dibi_db::driver_by_id("postgres")
        .unwrap()
        .explorer()
        .kinds
        .iter()
        .map(|k| k.id)
        .collect();
    assert!(crate_kinds.contains(&"foreign") && !pg_kinds.contains(&"foreign"));
    // A view is never editable.
    for d in &drivers {
        assert!(!d.kind("views").unwrap().writable, "{}", d.id());
        assert!(d.kind("tables").unwrap().writable, "{}", d.id());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cratedb_lists_every_user_schema_as_a_container_with_its_objects() {
    let Some(conn) = connect_or_skip(&crate_profile()).await else {
        return;
    };
    for sql in [
        "DROP VIEW IF EXISTS foo.dibi_v",
        "DROP TABLE IF EXISTS foo.dibi_t",
        "DROP TABLE IF EXISTS bar.dibi_t",
        "DROP FUNCTION IF EXISTS foo.dibi_fn(integer, integer)",
    ] {
        let _ = conn.execute(sql, 1).await;
    }
    conn.execute("CREATE TABLE foo.dibi_t (id INT PRIMARY KEY, v TEXT)", 1)
        .await
        .unwrap();
    conn.execute("CREATE TABLE bar.dibi_t (id INT)", 1)
        .await
        .unwrap();
    conn.execute("CREATE VIEW foo.dibi_v AS SELECT id FROM foo.dibi_t", 1)
        .await
        .unwrap();
    conn.execute(
        "CREATE FUNCTION foo.dibi_fn(a integer, b integer) RETURNS integer LANGUAGE javascript AS 'function dibi_fn(a, b) { return a + b; }'",
        1,
    )
    .await
    .unwrap();

    let containers = conn.containers().await.unwrap();
    for wanted in ["doc", "foo", "bar"] {
        assert!(
            containers.contains(&wanted.to_string()),
            "{wanted} must be a container: {containers:?}"
        );
    }
    for hidden in ["sys", "pg_catalog", "information_schema", "blob"] {
        assert!(
            !containers.contains(&hidden.to_string()),
            "{hidden}: {containers:?}"
        );
    }

    // Other tools and tests may have left objects in these schemas; only ours are checked.
    let names = |objs: &[dibi_db::Object]| {
        objs.iter()
            .filter(|o| o.name.starts_with("dibi_"))
            .map(|o| o.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&conn.objects("foo", "tables").await.unwrap()),
        ["dibi_t"]
    );
    assert_eq!(
        names(&conn.objects("foo", "views").await.unwrap()),
        ["dibi_v"]
    );
    assert_eq!(
        names(&conn.objects("bar", "tables").await.unwrap()),
        ["dibi_t"]
    );
    assert!(
        names(&conn.objects("bar", "views").await.unwrap()).is_empty(),
        "foo's view must not appear under bar"
    );

    let fns: Vec<_> = conn
        .objects("foo", "functions")
        .await
        .unwrap()
        .into_iter()
        .filter(|f| f.name.starts_with("dibi_"))
        .collect();
    assert_eq!(fns.len(), 1);
    assert_eq!(
        (fns[0].name.as_str(), fns[0].detail.as_str()),
        ("dibi_fn", "integer, integer")
    );
    assert!(
        fns[0].info.contains("integer") && fns[0].info.contains("javascript"),
        "{}",
        fns[0].info
    );
    let def = conn.definition(&fns[0]).await.unwrap();
    assert!(def.starts_with("CREATE OR REPLACE FUNCTION \"foo\".\"dibi_fn\"(integer, integer) RETURNS integer LANGUAGE javascript AS '"), "{def}");
    // What it prints, the server accepts back.
    conn.execute(&def, 1).await.unwrap();

    let table = conn
        .objects("foo", "tables")
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.name == "dibi_t")
        .unwrap();
    assert!(
        conn.definition(&table)
            .await
            .unwrap()
            .to_uppercase()
            .contains("CREATE TABLE")
    );
    let view = conn
        .objects("foo", "views")
        .await
        .unwrap()
        .into_iter()
        .find(|v| v.name == "dibi_v")
        .unwrap();
    assert!(conn.definition(&view).await.unwrap().contains("dibi_t"));
    assert!(
        conn.databases().await.unwrap().is_empty(),
        "CrateDB has one database"
    );

    for sql in [
        "DROP VIEW foo.dibi_v",
        "DROP TABLE foo.dibi_t",
        "DROP TABLE bar.dibi_t",
        "DROP FUNCTION foo.dibi_fn(integer, integer)",
    ] {
        conn.execute(sql, 1).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_lists_schemas_tables_views_functions_and_databases() {
    let Some(conn) = connect_or_skip(&postgres_profile()).await else {
        return;
    };
    for sql in [
        "DROP VIEW IF EXISTS public.dibi_v",
        "DROP MATERIALIZED VIEW IF EXISTS public.dibi_mv",
        "DROP TABLE IF EXISTS public.dibi_t CASCADE",
        "DROP FUNCTION IF EXISTS public.dibi_fn(integer, integer)",
        "DROP FUNCTION IF EXISTS public.dibi_fn(text, text)",
        "DROP PROCEDURE IF EXISTS public.dibi_proc()",
    ] {
        conn.execute(sql, 1).await.unwrap();
    }
    conn.execute("CREATE TABLE public.dibi_t (id INT PRIMARY KEY)", 1)
        .await
        .unwrap();
    conn.execute(
        "CREATE VIEW public.dibi_v AS SELECT id FROM public.dibi_t",
        1,
    )
    .await
    .unwrap();
    conn.execute(
        "CREATE MATERIALIZED VIEW public.dibi_mv AS SELECT id FROM public.dibi_t",
        1,
    )
    .await
    .unwrap();
    for sql in [
        "CREATE FUNCTION public.dibi_fn(a integer, b integer) RETURNS integer LANGUAGE sql AS $$ SELECT a + b $$",
        "CREATE FUNCTION public.dibi_fn(a text, b text) RETURNS text LANGUAGE sql AS $$ SELECT a || b $$",
        "CREATE PROCEDURE public.dibi_proc() LANGUAGE sql AS $$ SELECT 1 $$",
    ] {
        conn.execute(sql, 1).await.unwrap();
    }

    let containers = conn.containers().await.unwrap();
    assert!(containers.contains(&"public".to_string()));
    assert!(
        !containers
            .iter()
            .any(|c| c.starts_with("pg_") || c == "information_schema"),
        "{containers:?}"
    );

    // Other tests create `dibi_*` tables in this schema at the same time, so only these names count.
    let ours = |objs: Vec<dibi_db::Object>| -> Vec<dibi_db::Object> {
        const MINE: [&str; 5] = ["dibi_t", "dibi_v", "dibi_mv", "dibi_fn", "dibi_proc"];
        objs.into_iter()
            .filter(|o| MINE.contains(&o.name.as_str()))
            .collect()
    };
    let tables = ours(conn.objects("public", "tables").await.unwrap());
    assert_eq!(tables.len(), 1);
    let views = ours(conn.objects("public", "views").await.unwrap());
    assert_eq!(
        views.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(),
        ["dibi_mv", "dibi_v"],
        "views and materialized views"
    );

    let fns = ours(conn.objects("public", "functions").await.unwrap());
    assert_eq!(fns.len(), 3, "{fns:?}");
    let ints = fns
        .iter()
        .find(|f| f.detail == "a integer, b integer")
        .expect("integer overload");
    assert!(
        ints.info.contains("integer") && ints.info.contains("sql"),
        "{}",
        ints.info
    );
    assert!(
        fns.iter()
            .any(|f| f.name == "dibi_proc" && f.info.contains("procedure"))
    );
    let def = conn.definition(ints).await.unwrap();
    assert!(
        def.contains("CREATE OR REPLACE FUNCTION public.dibi_fn(a integer, b integer)")
            && def.contains("SELECT a + b"),
        "{def}"
    );
    let texts = fns.iter().find(|f| f.detail == "a text, b text").unwrap();
    assert!(
        conn.definition(texts).await.unwrap().contains("a || b"),
        "each overload has its own definition"
    );
    assert!(
        conn.definition(&views[1])
            .await
            .unwrap()
            .contains("CREATE OR REPLACE VIEW")
    );
    assert!(
        conn.definition(&views[0])
            .await
            .unwrap()
            .contains("CREATE MATERIALIZED VIEW")
    );
    let ddl = conn.definition(&tables[0]).await.unwrap();
    assert!(
        ddl.starts_with("CREATE TABLE \"public\".\"dibi_t\" (") && ddl.contains("PRIMARY KEY"),
        "{ddl}"
    );
    // An aggregate has no definition to print; that is said instead of failing.
    let agg = conn
        .objects("pg_catalog", "functions")
        .await
        .unwrap()
        .into_iter()
        .find(|f| f.info.contains("aggregate"))
        .expect("an aggregate");
    assert!(conn.definition(&agg).await.unwrap().starts_with("-- "));

    let dbs = conn.databases().await.unwrap();
    assert!(
        dbs.contains(&"postgres".to_string()) && dbs.contains(&"dibi".to_string()),
        "{dbs:?}"
    );

    for sql in [
        "DROP VIEW public.dibi_v",
        "DROP MATERIALIZED VIEW public.dibi_mv",
        "DROP TABLE public.dibi_t",
        "DROP FUNCTION public.dibi_fn(integer, integer)",
        "DROP FUNCTION public.dibi_fn(text, text)",
        "DROP PROCEDURE public.dibi_proc()",
    ] {
        conn.execute(sql, 1).await.unwrap();
    }
}

// ---- Structure SQL and the statement log ----

#[tokio::test(flavor = "multi_thread")]
async fn a_postgres_table_definition_is_complete_and_can_be_run_again() {
    let Some(conn) = connect_or_skip(&postgres_profile()).await else {
        return;
    };
    for sql in [
        "DROP TABLE IF EXISTS public.ddlcheck_child",
        "DROP TABLE IF EXISTS public.ddlcheck_parent",
    ] {
        conn.execute(sql, 1).await.unwrap();
    }
    conn.execute(
        "CREATE TABLE public.ddlcheck_parent (id INT PRIMARY KEY)",
        1,
    )
    .await
    .unwrap();
    conn.execute(
        "CREATE TABLE public.ddlcheck_child (\
           id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
           parent_id INT NOT NULL REFERENCES public.ddlcheck_parent (id), \
           label TEXT DEFAULT 'none' NOT NULL, \
           price NUMERIC(10,2) CHECK (price >= 0), \
           code VARCHAR(8) UNIQUE, \
           price_x2 NUMERIC GENERATED ALWAYS AS (price * 2) STORED)",
        1,
    )
    .await
    .unwrap();
    conn.execute(
        "CREATE INDEX ddlcheck_child_label_idx ON public.ddlcheck_child (label, price)",
        1,
    )
    .await
    .unwrap();

    let child = conn
        .objects("public", "tables")
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.name == "ddlcheck_child")
        .unwrap();
    let ddl = conn.definition(&child).await.unwrap();
    for part in [
        "CREATE TABLE \"public\".\"ddlcheck_child\" (",
        "\"id\" integer GENERATED ALWAYS AS IDENTITY NOT NULL",
        "\"parent_id\" integer NOT NULL",
        "\"label\" text DEFAULT 'none'::text NOT NULL",
        "\"price\" numeric(10,2)",
        "\"code\" character varying(8)",
        "GENERATED ALWAYS AS ((price * (2)::numeric)) STORED",
        "PRIMARY KEY (id)",
        "UNIQUE (code)",
        "FOREIGN KEY (parent_id) REFERENCES ddlcheck_parent(id)",
        "CHECK ((price >= (0)::numeric))",
        "CREATE INDEX ddlcheck_child_label_idx ON public.ddlcheck_child USING btree (label, price);",
    ] {
        assert!(ddl.contains(part), "missing `{part}` in:\n{ddl}");
    }
    assert_eq!(
        ddl.matches("CREATE INDEX").count(),
        1,
        "indexes behind constraints are not repeated: {ddl}"
    );

    // Run what it printed and read it again: the same text comes back.
    conn.execute("DROP TABLE public.ddlcheck_child", 1)
        .await
        .unwrap();
    conn.execute(&ddl, 1)
        .await
        .unwrap_or_else(|e| panic!("the printed definition must run: {e:#}\n{ddl}"));
    let again = conn.definition(&child).await.unwrap();
    assert_eq!(again, ddl, "the definition must survive a round trip");
    for sql in [
        "DROP TABLE public.ddlcheck_child",
        "DROP TABLE public.ddlcheck_parent",
    ] {
        conn.execute(sql, 1).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_statement_is_logged_with_its_outcome() {
    for profile in [crate_profile(), postgres_profile()] {
        let Some(conn) = connect_or_skip(&profile).await else {
            continue;
        };
        conn.take_log();
        conn.execute("SELECT 1 AS one", 10).await.unwrap();
        assert!(
            conn.execute("SELECT * FROM dibi_no_such_table", 10)
                .await
                .is_err()
        );
        let long = format!("SELECT '{}' AS big", "x".repeat(10_000));
        conn.execute(&long, 10).await.unwrap();
        let log = conn.take_log();
        assert_eq!(log.len(), 3, "{}: {log:?}", profile.name);
        assert_eq!(log[0].sql, "SELECT 1 AS one");
        assert_eq!(log[0].rows, Some(1));
        assert!(log[0].error.is_none());
        assert!(
            log[1]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("dibi_no_such_table")),
            "{:?}",
            log[1]
        );
        assert!(log[1].rows.is_none());
        assert!(
            log[2].sql.len() < 4200 && log[2].sql.ends_with(" ..."),
            "long statements are cut: {}",
            log[2].sql.len()
        );
        assert!(
            log[0].at <= log[1].at && log[1].at <= log[2].at,
            "oldest first"
        );
        assert!(conn.take_log().is_empty(), "reading the log empties it");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_is_logged_with_the_rows_it_touched() {
    let Some(conn) = connect_or_skip(&postgres_profile()).await else {
        return;
    };
    conn.execute("DROP TABLE IF EXISTS logrows_t", 10)
        .await
        .unwrap();
    conn.execute("CREATE TABLE logrows_t (id int PRIMARY KEY)", 10)
        .await
        .unwrap();
    conn.take_log();
    conn.execute(
        "INSERT INTO logrows_t SELECT g FROM generate_series(1, 7) g",
        10,
    )
    .await
    .unwrap();
    let log = conn.take_log();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].rows, Some(7), "{log:?}");
    conn.execute("DROP TABLE logrows_t", 10).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_postgres_table_without_statistics_has_no_row_estimate() {
    let Some(conn) = connect_or_skip(&postgres_profile()).await else {
        return;
    };
    conn.execute("DROP TABLE IF EXISTS rowest_t", 10)
        .await
        .unwrap();
    conn.execute("CREATE TABLE rowest_t (id int PRIMARY KEY)", 10)
        .await
        .unwrap();
    conn.execute(
        "INSERT INTO rowest_t SELECT g FROM generate_series(1, 300) g",
        10,
    )
    .await
    .unwrap();
    // Nobody has analysed it: the planner says 0 (or -1), which must not become "of ~0".
    // (Autovacuum may get there first on a busy server, so only the "no answer" side is exact.)
    let before = conn.row_count("public", "rowest_t", None).await;
    if let Ok((n, exact)) = before {
        assert!(n > 0 && !exact, "an estimate is never 0: {n}");
    }
    conn.execute("ANALYZE rowest_t", 10).await.unwrap();
    let (n, exact) = conn.row_count("public", "rowest_t", None).await.unwrap();
    assert_eq!((n, exact), (300, false));
    conn.execute("DROP TABLE rowest_t", 10).await.unwrap();
}
