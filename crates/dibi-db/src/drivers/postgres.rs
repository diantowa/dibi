//! PostgreSQL: databases above schemas; tables, views and functions inside a schema.

use crate::driver::{Defaults, Driver, Explorer, Fut, Icon, Object, ObjectKind, Open};
use crate::{Connection, Dialect, literal, quote_ident};

pub struct PostgresDriver;

const KINDS: &[ObjectKind] = &[
    ObjectKind {
        id: "tables",
        label: "Tables",
        icon: Icon::Table,
        open: Open::Rows,
        writable: true,
        has_definition: true,
    },
    ObjectKind {
        id: "views",
        label: "Views",
        icon: Icon::View,
        open: Open::Rows,
        writable: false,
        has_definition: true,
    },
    ObjectKind {
        id: "functions",
        label: "Functions",
        icon: Icon::Function,
        open: Open::Definition,
        writable: false,
        has_definition: true,
    },
];

impl Driver for PostgresDriver {
    fn id(&self) -> &'static str {
        "postgres"
    }
    fn name(&self) -> &'static str {
        "PostgreSQL"
    }
    fn note(&self) -> &'static str {
        "PostgreSQL 11 and later, and anything that speaks its protocol"
    }
    fn badge(&self) -> (&'static str, [u8; 3]) {
        ("Pg", [51, 122, 183])
    }
    fn dialect(&self) -> Dialect {
        Dialect::Postgres
    }
    fn url_schemes(&self) -> &'static [&'static str] {
        &["postgres", "postgresql"]
    }
    fn database_hint(&self) -> &'static str {
        "database name"
    }
    fn defaults(&self) -> Defaults {
        Defaults {
            port: 5432,
            user: "postgres",
            database: "postgres",
        }
    }
    fn default_container(&self) -> &'static str {
        "public"
    }
    fn explorer(&self) -> Explorer {
        Explorer {
            container: "Schemas",
            kinds: KINDS,
        }
    }

    fn containers<'a>(&'a self, c: &'a Connection) -> Fut<'a, Vec<String>> {
        Box::pin(async move {
            c.single_column(
                "SELECT nspname FROM pg_namespace \
                 WHERE nspname NOT LIKE 'pg\\_%' AND nspname <> 'information_schema' ORDER BY nspname",
            )
            .await
        })
    }

    fn objects<'a>(
        &'a self,
        c: &'a Connection,
        container: &'a str,
        kind: &'a str,
    ) -> Fut<'a, Vec<Object>> {
        Box::pin(async move {
            let (sql, id): (String, &'static str) = match kind {
                "tables" => (
                    format!(
                        "SELECT table_name, '', '' FROM information_schema.tables \
                         WHERE table_schema = {} AND table_type = 'BASE TABLE' ORDER BY table_name",
                        literal(container)
                    ),
                    "tables",
                ),
                "views" => (
                    // Plain views and materialized views, which information_schema does not list.
                    format!(
                        "SELECT name, '', '' FROM (\
                           SELECT table_name AS name FROM information_schema.views WHERE table_schema = {0} \
                           UNION SELECT matviewname FROM pg_matviews WHERE schemaname = {0}) v ORDER BY name",
                        literal(container)
                    ),
                    "views",
                ),
                "functions" => (
                    format!(
                        "SELECT p.proname, pg_get_function_identity_arguments(p.oid), \
                                trim(COALESCE(pg_get_function_result(p.oid), '') || '  ' || l.lanname || \
                                     CASE p.prokind WHEN 'p' THEN '  procedure' WHEN 'a' THEN '  aggregate' WHEN 'w' THEN '  window' ELSE '' END) \
                         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace JOIN pg_language l ON l.oid = p.prolang \
                         WHERE n.nspname = {} ORDER BY p.proname, 2",
                        literal(container)
                    ),
                    "functions",
                ),
                other => anyhow::bail!("PostgreSQL has no object kind '{other}'"),
            };
            let result = c.run(&sql, usize::MAX).await?;
            Ok(result
                .rows
                .into_iter()
                .map(|row| {
                    let cell = |i: usize| row[i].clone().unwrap_or_default();
                    Object {
                        container: container.to_string(),
                        kind: id,
                        name: cell(0),
                        detail: cell(1),
                        info: cell(2),
                    }
                })
                .collect())
        })
    }

    fn definition<'a>(&'a self, c: &'a Connection, o: &'a Object) -> Fut<'a, String> {
        Box::pin(async move {
            let sql = match o.kind {
                "functions" => format!(
                    "SELECT CASE WHEN p.prokind IN ('f', 'p') THEN pg_get_functiondef(p.oid) \
                            ELSE '-- ' || p.proname || ' is an ' || CASE p.prokind WHEN 'a' THEN 'aggregate' ELSE 'window' END \
                                 || ' function; PostgreSQL does not print a definition for it.' END \
                     FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                     WHERE n.nspname = {} AND p.proname = {} AND pg_get_function_identity_arguments(p.oid) = {}",
                    literal(&o.container),
                    literal(&o.name),
                    literal(&o.detail)
                ),
                "views" => {
                    let qualified =
                        format!("{}.{}", quote_ident(&o.container), quote_ident(&o.name));
                    format!(
                        "SELECT CASE WHEN c.relkind = 'm' THEN 'CREATE MATERIALIZED VIEW ' ELSE 'CREATE OR REPLACE VIEW ' END \
                                || {} || E' AS\\n' || pg_get_viewdef(c.oid, true) \
                         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                         WHERE n.nspname = {} AND c.relname = {}",
                        literal(&qualified),
                        literal(&o.container),
                        literal(&o.name)
                    )
                }
                "tables" => return table_definition(c, o).await,
                other => anyhow::bail!("PostgreSQL prints no definition for {other} yet"),
            };
            let r = c.run(&sql, 1).await?;
            Ok(r.rows
                .first()
                .and_then(|r| r[0].clone())
                .unwrap_or_else(|| "-- it no longer exists".into()))
        })
    }

    fn databases<'a>(&'a self, c: &'a Connection) -> Fut<'a, Vec<String>> {
        Box::pin(async move {
            c.single_column("SELECT datname FROM pg_database WHERE NOT datistemplate AND datallowconn ORDER BY datname")
                .await
        })
    }
}

/// `CREATE TABLE` for a table, built from the catalog: every column with its type, default, identity or
/// generation and NOT NULL, then the constraints exactly as the server prints them, then the indexes that
/// are not already implied by a constraint.
async fn table_definition(c: &Connection, o: &Object) -> anyhow::Result<String> {
    let qualified = format!("{}.{}", quote_ident(&o.container), quote_ident(&o.name));
    let relation = format!("{}::regclass", literal(&qualified));

    let columns = c
        .run(
            &format!(
                "SELECT a.attname, format_type(a.atttypid, a.atttypmod), a.attnotnull, pg_get_expr(d.adbin, d.adrelid), \
                        a.attidentity::text, a.attgenerated::text \
                 FROM pg_attribute a LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                 WHERE a.attrelid = {relation} AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum"
            ),
            usize::MAX,
        )
        .await?;
    let mut lines: Vec<String> = Vec::new();
    for row in &columns.rows {
        let cell = |i: usize| row[i].clone().unwrap_or_default();
        let mut line = format!("  {} {}", quote_ident(&cell(0)), cell(1));
        match cell(4).as_str() {
            "a" => line.push_str(" GENERATED ALWAYS AS IDENTITY"),
            "d" => line.push_str(" GENERATED BY DEFAULT AS IDENTITY"),
            _ => {}
        }
        if cell(5) == "s" {
            line.push_str(&format!(" GENERATED ALWAYS AS ({}) STORED", cell(3)));
        } else if !cell(3).is_empty() && cell(4).is_empty() {
            line.push_str(&format!(" DEFAULT {}", cell(3)));
        }
        if row[2].as_deref() == Some("t") {
            line.push_str(" NOT NULL");
        }
        lines.push(line);
    }
    if lines.is_empty() {
        return Ok("-- the table no longer exists".into());
    }

    let constraints = c
        .run(
            &format!(
                "SELECT conname, pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = {relation} \
                 ORDER BY CASE contype WHEN 'p' THEN 0 WHEN 'u' THEN 1 WHEN 'f' THEN 2 ELSE 3 END, conname"
            ),
            usize::MAX,
        )
        .await?;
    for row in &constraints.rows {
        lines.push(format!(
            "  CONSTRAINT {} {}",
            quote_ident(&row[0].clone().unwrap_or_default()),
            row[1].clone().unwrap_or_default()
        ));
    }
    let mut out = format!("CREATE TABLE {qualified} (\n{}\n);", lines.join(",\n"));

    let indexes = c
        .run(
            &format!(
                "SELECT indexdef FROM pg_indexes WHERE schemaname = {} AND tablename = {} \
                 AND indexname NOT IN (SELECT conname FROM pg_constraint WHERE conrelid = {relation}) ORDER BY indexname",
                literal(&o.container),
                literal(&o.name)
            ),
            usize::MAX,
        )
        .await?;
    for row in &indexes.rows {
        out.push_str(&format!("\n{};", row[0].clone().unwrap_or_default()));
    }
    Ok(out)
}
