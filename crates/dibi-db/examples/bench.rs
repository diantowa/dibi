//! Timings for the operations a grid does on huge tables. Run against a live CrateDB:
//!
//!     cargo run --release -p dibi-db --example bench
//!
//! Expects `doc.bench_tall` (millions of rows) and `doc.bench_wide` (hundreds of columns); see docs/performance.md.

use std::time::Instant;

use dibi_db::{Connection, Dialect, PageRequest, Position, Profile, QueryResult, TableInfo};

fn bytes(r: &QueryResult) -> usize {
    r.rows
        .iter()
        .flatten()
        .map(|c| c.as_ref().map_or(0, |s| s.len()))
        .sum()
}

async fn read(
    conn: &Connection,
    table: &str,
    info: &TableInfo,
    position: Position,
    columns: Option<&[String]>,
) -> anyhow::Result<QueryResult> {
    conn.read_page(&PageRequest {
        schema: "doc",
        table,
        info,
        columns,
        position,
        limit: 200,
        filter: None,
        sort: &[],
    })
    .await
}

fn ms(t: Instant) -> String {
    format!("{:>8.1} ms", t.elapsed().as_secs_f64() * 1000.0)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let profile = Profile {
        name: "bench".into(),
        dialect: Dialect::CrateDb,
        host: "localhost".into(),
        port: std::env::var("DIBI_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(5433),
        user: "crate".into(),
        password: None,
        database: "doc".into(),
        ..Default::default()
    };
    let conn = Connection::connect(&profile).await?;

    for table in ["bench_tall", "bench_wide"] {
        println!("== doc.{table}");
        let t = Instant::now();
        let info = conn.table_info("doc", table).await?;
        println!(
            "table_info                    {}  ({} columns)",
            ms(t),
            info.columns.len()
        );

        let t = Instant::now();
        let first = read(&conn, table, &info, Position::First, None).await?;
        println!(
            "page, First                   {}  ({} cols, {} KiB of text)",
            ms(t),
            first.columns.len(),
            bytes(&first) / 1024
        );

        let t = Instant::now();
        let (total, _) = conn.row_count("doc", table, None).await?;
        println!("row_count                     {}  = {total}", ms(t));

        let pk = &info.primary_key[0];
        let mut key = vec![];
        for pct in [50u64, 90, 99] {
            let offset = total * pct / 100;
            let t = Instant::now();
            let _ = read(&conn, table, &info, Position::Offset(offset), None).await?;
            println!(
                "page, OFFSET at {pct:>2}%           {}  (offset {offset})",
                ms(t)
            );
            if pct == 50 {
                let mid = conn
                    .execute(&format!("SELECT \"{pk}\" FROM doc.{table} ORDER BY \"{pk}\" LIMIT 1 OFFSET {offset}"), 1)
                    .await?;
                key = vec![mid.rows[0][0].clone()];
            }
        }
        let t = Instant::now();
        let r = read(&conn, table, &info, Position::After(key.clone()), None).await?;
        println!(
            "page, keyset After at 50%     {}  ({} rows)",
            ms(t),
            r.rows.len()
        );
        let t = Instant::now();
        let _ = read(&conn, table, &info, Position::Before(key), None).await?;
        println!("page, keyset Before at 50%    {}", ms(t));
        let t = Instant::now();
        let _ = read(&conn, table, &info, Position::Last, None).await?;
        println!("page, Last                    {}", ms(t));

        if info.columns.len() > 100 {
            let few: Vec<String> = info
                .columns
                .iter()
                .skip(1)
                .take(20)
                .map(|c| c.name.clone())
                .collect();
            let t = Instant::now();
            let r = read(&conn, table, &info, Position::First, Some(&few)).await?;
            println!(
                "page, 20 chosen columns       {}  ({} cols, {} KiB of text)",
                ms(t),
                r.columns.len(),
                bytes(&r) / 1024
            );
        }

        let t = Instant::now();
        let r = conn
            .execute(&format!("SELECT * FROM doc.{table}"), 5_000)
            .await?;
        println!(
            "SELECT * capped at 5000 rows  {}  ({} rows, {} KiB of text, truncated={})",
            ms(t),
            r.rows.len(),
            bytes(&r) / 1024,
            r.truncated
        );
    }
    Ok(())
}
