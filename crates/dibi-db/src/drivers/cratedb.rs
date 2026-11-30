//! CrateDB: schemas (`doc`, plus whatever the user made: `foo`, `bar`) holding tables, views, foreign tables and
//! user-defined functions. There is one database per cluster, so there is nothing above the schemas.

use crate::driver::{Defaults, Driver, Explorer, Fut, Icon, Object, ObjectKind, Open};
use crate::{Connection, Dialect, literal, quote_ident};

pub struct CrateDbDriver;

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
        id: "foreign",
        label: "Foreign tables",
        icon: Icon::Table,
        open: Open::Rows,
        writable: false,
        has_definition: false,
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

impl Driver for CrateDbDriver {
    fn id(&self) -> &'static str {
        "cratedb"
    }
    fn name(&self) -> &'static str {
        "CrateDB"
    }
    fn note(&self) -> &'static str {
        "CrateDB over its PostgreSQL wire protocol (port 5432 by default)"
    }
    fn badge(&self) -> (&'static str, [u8; 3]) {
        ("Cr", [0, 150, 136])
    }
    fn dialect(&self) -> Dialect {
        Dialect::CrateDb
    }
    fn url_schemes(&self) -> &'static [&'static str] {
        &["crate", "cratedb"]
    }
    fn database_hint(&self) -> &'static str {
        "schema, usually doc"
    }
    fn defaults(&self) -> Defaults {
        Defaults {
            port: 5432,
            user: "crate",
            database: "doc",
        }
    }
    fn default_container(&self) -> &'static str {
        "doc"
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
                "SELECT schema_name FROM information_schema.schemata \
                 WHERE schema_name NOT IN ('information_schema', 'pg_catalog', 'sys', 'blob') ORDER BY schema_name",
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
                "tables" | "views" | "foreign" => {
                    let table_type = match kind {
                        "tables" => "BASE TABLE",
                        "views" => "VIEW",
                        _ => "FOREIGN",
                    };
                    let id = match kind {
                        "tables" => "tables",
                        "views" => "views",
                        _ => "foreign",
                    };
                    (
                        format!(
                            "SELECT table_name, '', '' FROM information_schema.tables \
                             WHERE table_schema = {} AND table_type = '{table_type}' ORDER BY table_name",
                            literal(container)
                        ),
                        id,
                    )
                }
                "functions" => (
                    format!(
                        "SELECT routine_name, specific_name, trim(COALESCE(data_type, '') || '  ' || COALESCE(routine_body, '')) \
                         FROM information_schema.routines WHERE routine_schema = {} ORDER BY routine_name, specific_name",
                        literal(container)
                    ),
                    "functions",
                ),
                other => anyhow::bail!("CrateDB has no object kind '{other}'"),
            };
            let result = c.run(&sql, usize::MAX).await?;
            Ok(result
                .rows
                .into_iter()
                .map(|row| {
                    let cell = |i: usize| row[i].clone().unwrap_or_default();
                    let mut detail = cell(1);
                    if id == "functions" {
                        // `name(integer, integer)`: the argument types sit between the outer parentheses.
                        detail = match (detail.find('('), detail.rfind(')')) {
                            (Some(open), Some(close)) if close > open => {
                                detail[open + 1..close].to_string()
                            }
                            _ => String::new(),
                        };
                    }
                    Object {
                        container: container.to_string(),
                        kind: id,
                        name: cell(0),
                        detail,
                        info: cell(2),
                    }
                })
                .collect())
        })
    }

    fn definition<'a>(&'a self, c: &'a Connection, o: &'a Object) -> Fut<'a, String> {
        Box::pin(async move {
            let qualified = format!("{}.{}", quote_ident(&o.container), quote_ident(&o.name));
            match o.kind {
                "functions" => {
                    let signature = format!("{}({})", o.name, o.detail);
                    let sql = format!(
                        "SELECT routine_definition, COALESCE(data_type, ''), COALESCE(routine_body, '') \
                         FROM information_schema.routines WHERE routine_schema = {} AND specific_name = {}",
                        literal(&o.container),
                        literal(&signature)
                    );
                    let r = c.run(&sql, 1).await?;
                    let Some(row) = r.rows.first() else {
                        return Ok("-- the function no longer exists".into());
                    };
                    let cell = |i: usize| row[i].clone().unwrap_or_default();
                    Ok(format!(
                        "CREATE OR REPLACE FUNCTION {qualified}({}) RETURNS {} LANGUAGE {} AS {};",
                        o.detail,
                        cell(1),
                        cell(2),
                        literal(&cell(0))
                    ))
                }
                "tables" => {
                    let r = c.run(&format!("SHOW CREATE TABLE {qualified}"), 1).await?;
                    Ok(r.rows
                        .first()
                        .and_then(|r| r[0].clone())
                        .unwrap_or_default())
                }
                "views" => {
                    let sql = format!(
                        "SELECT view_definition FROM information_schema.views WHERE table_schema = {} AND table_name = {}",
                        literal(&o.container),
                        literal(&o.name)
                    );
                    let r = c.run(&sql, 1).await?;
                    let body = r
                        .rows
                        .first()
                        .and_then(|r| r[0].clone())
                        .unwrap_or_default();
                    Ok(format!("CREATE OR REPLACE VIEW {qualified} AS\n{body}"))
                }
                other => anyhow::bail!("CrateDB prints no definition for {other}"),
            }
        })
    }
}
