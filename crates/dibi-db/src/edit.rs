//! Staged row edits. A grid collects [`Change`]s, shows [`Change::to_sql`] as a preview, and the
//! connection applies them together with [`crate::Connection::apply`].

use anyhow::{Result, ensure};

use crate::meta::{Identity, TableInfo};
use crate::{literal, quote_ident};

/// A cell value as text. `None` is SQL NULL.
pub type Cell = Option<String>;

/// Column name and value pairs.
pub type Columns = Vec<(String, Cell)>;

/// Finds one row again: by primary key, or by CrateDB's `_id`, and optionally guarded so the change
/// only applies if nobody else wrote the row since it was read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowKey {
    /// Primary key columns and their values. Used when `row_id` is `None`.
    pub columns: Columns,
    /// CrateDB `_id`, for tables without a primary key.
    pub row_id: Option<String>,
    /// CrateDB `_seq_no` and `_primary_term` read with the row (optimistic concurrency).
    pub guard: Option<(String, String)>,
}

impl From<Columns> for RowKey {
    fn from(columns: Columns) -> Self {
        Self {
            columns,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// Columns left out are not sent, so the database defaults apply.
    Insert {
        values: Columns,
    },
    /// `key` identifies the row; `set` holds only the columns that changed.
    Update {
        key: RowKey,
        set: Columns,
    },
    Delete {
        key: RowKey,
    },
}

impl Change {
    /// The statement this change runs. Names go through [`quote_ident`]; values through
    /// [`TableInfo::value_sql`], which quotes text and rebuilds types the server cannot read as text.
    pub fn to_sql(&self, schema: &str, table: &str, info: &TableInfo) -> Result<String> {
        let target = format!("{}.{}", quote_ident(schema), quote_ident(table));
        match self {
            Change::Insert { values } if values.is_empty() => {
                Ok(format!("INSERT INTO {target} DEFAULT VALUES"))
            }
            Change::Insert { values } => {
                let cols = values
                    .iter()
                    .map(|(c, _)| quote_ident(c))
                    .collect::<Vec<_>>()
                    .join(", ");
                let vals = values
                    .iter()
                    .map(|(c, v)| info.value_sql(c, v))
                    .collect::<Result<Vec<_>>>()?
                    .join(", ");
                Ok(format!("INSERT INTO {target} ({cols}) VALUES ({vals})"))
            }
            Change::Update { key, set } => {
                ensure!(!set.is_empty(), "nothing to change");
                let where_ = where_key(key, info)?;
                let set = set
                    .iter()
                    .map(|(col, value)| {
                        Ok(format!(
                            "{} = {}",
                            quote_ident(col),
                            info.value_sql(col, value)?
                        ))
                    })
                    .collect::<Result<Vec<_>>>()?
                    .join(", ");
                Ok(format!("UPDATE {target} SET {set} WHERE {where_}"))
            }
            Change::Delete { key } => Ok(format!(
                "DELETE FROM {target} WHERE {}",
                where_key(key, info)?
            )),
        }
    }

    /// The statement that is actually sent. For an insert into a CrateDB table with a primary key this adds
    /// `ON CONFLICT DO NOTHING`, so a duplicate key comes back as "0 rows" instead of as a server error.
    ///
    /// Why: on CrateDB 6.5 an error raised while *executing* an insert (a duplicate key) is sometimes never
    /// delivered to the client, which then waits forever (see docs/cratedb.md, 1.6, and the stress test
    /// in docs/performance.md). Counting rows avoids that error path, and reads as the same thing to the user.
    pub fn to_exec_sql(&self, schema: &str, table: &str, info: &TableInfo) -> Result<String> {
        let sql = self.to_sql(schema, table, info)?;
        let on_conflict_works =
            info.dialect == Some(crate::Dialect::CrateDb) && !info.primary_key.is_empty();
        match self {
            Change::Insert { values } if on_conflict_works && !values.is_empty() => {
                let key = info
                    .primary_key
                    .iter()
                    .map(|c| quote_ident(c))
                    .collect::<Vec<_>>()
                    .join(", ");
                Ok(format!("{sql} ON CONFLICT ({key}) DO NOTHING"))
            }
            _ => Ok(sql),
        }
    }

    /// Why a statement that touched no row failed, in words for the user.
    pub(crate) fn no_row_message(&self) -> &'static str {
        match self {
            Change::Insert { .. } => {
                "no row was inserted: a row with this primary key already exists"
            }
            _ => {
                "expected to change 1 row but none matched; the row was changed or deleted by someone else"
            }
        }
    }
}

fn where_key(key: &RowKey, info: &TableInfo) -> Result<String> {
    let mut parts = Vec::new();
    match (&key.row_id, info.identity) {
        (Some(id), _) => parts.push(format!("{} = {}", quote_ident("_id"), literal(id))),
        (None, Identity::None) => {
            anyhow::bail!("this table has no primary key, so rows cannot be edited or deleted")
        }
        (None, _) => {
            ensure!(
                !key.columns.is_empty(),
                "this table has no primary key, so rows cannot be edited or deleted"
            );
            for (col, value) in &key.columns {
                parts.push(match value {
                    Some(text) => format!("{} = {}", quote_ident(col), literal(text)),
                    None => format!("{} IS NULL", quote_ident(col)),
                });
            }
        }
    }
    if let Some((seq_no, primary_term)) = &key.guard {
        // Both are numbers from the server; refuse anything else instead of quoting it into SQL.
        ensure!(
            seq_no.parse::<u64>().is_ok() && primary_term.parse::<u64>().is_ok(),
            "row version is not a number"
        );
        parts.push(format!("{} = {seq_no}", quote_ident("_seq_no")));
        parts.push(format!("{} = {primary_term}", quote_ident("_primary_term")));
    }
    Ok(parts.join(" AND "))
}

/// What [`crate::Connection::apply`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub statements: usize,
    pub rows_affected: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::Identity;

    fn c(name: &str, v: &str) -> (String, Cell) {
        (name.to_string(), Some(v.to_string()))
    }

    fn pk() -> TableInfo {
        TableInfo {
            identity: Identity::PrimaryKey,
            ..Default::default()
        }
    }

    #[test]
    fn update_sets_changed_columns_and_filters_on_key() {
        let change = Change::Update {
            key: vec![c("id", "7")].into(),
            set: vec![c("name", "o'neil"), ("note".into(), None)],
        };
        assert_eq!(
            change.to_sql("doc", "people", &pk()).unwrap(),
            "UPDATE \"doc\".\"people\" SET \"name\" = 'o''neil', \"note\" = NULL WHERE \"id\" = '7'"
        );
    }

    #[test]
    fn null_key_uses_is_null() {
        let change = Change::Delete {
            key: vec![("a".into(), None), c("b", "1")].into(),
        };
        assert_eq!(
            change.to_sql("s", "t", &pk()).unwrap(),
            "DELETE FROM \"s\".\"t\" WHERE \"a\" IS NULL AND \"b\" = '1'"
        );
    }

    #[test]
    fn guard_adds_row_version_checks() {
        let key = RowKey {
            columns: vec![c("id", "1")],
            row_id: None,
            guard: Some(("14".into(), "1".into())),
        };
        let sql = Change::Delete { key }.to_sql("s", "t", &pk()).unwrap();
        assert_eq!(
            sql,
            "DELETE FROM \"s\".\"t\" WHERE \"id\" = '1' AND \"_seq_no\" = 14 AND \"_primary_term\" = 1"
        );
    }

    #[test]
    fn row_id_replaces_the_primary_key_for_keyless_tables() {
        let info = TableInfo {
            identity: Identity::RowId,
            ..Default::default()
        };
        let key = RowKey {
            columns: vec![],
            row_id: Some("abc'd".into()),
            guard: Some(("1".into(), "1".into())),
        };
        let sql = Change::Update {
            key,
            set: vec![c("a", "1")],
        }
        .to_sql("s", "t", &info)
        .unwrap();
        assert_eq!(
            sql,
            "UPDATE \"s\".\"t\" SET \"a\" = '1' WHERE \"_id\" = 'abc''d' AND \"_seq_no\" = 1 AND \"_primary_term\" = 1"
        );
    }

    #[test]
    fn a_version_that_is_not_a_number_is_refused() {
        let key = RowKey {
            columns: vec![c("id", "1")],
            row_id: None,
            guard: Some(("1; DROP".into(), "1".into())),
        };
        assert!(Change::Delete { key }.to_sql("s", "t", &pk()).is_err());
    }

    #[test]
    fn crate_inserts_use_on_conflict_so_a_duplicate_is_a_row_count() {
        let info = TableInfo {
            dialect: Some(crate::Dialect::CrateDb),
            primary_key: vec!["id".into(), "tenant".into()],
            identity: Identity::PrimaryKey,
            ..Default::default()
        };
        let insert = Change::Insert {
            values: vec![c("id", "1"), c("tenant", "a")],
        };
        assert_eq!(
            insert.to_exec_sql("s", "t", &info).unwrap(),
            "INSERT INTO \"s\".\"t\" (\"id\", \"tenant\") VALUES ('1', 'a') ON CONFLICT (\"id\", \"tenant\") DO NOTHING"
        );
        // The preview shows the plain statement.
        assert!(
            !insert
                .to_sql("s", "t", &info)
                .unwrap()
                .contains("ON CONFLICT")
        );
        // PostgreSQL reports a duplicate properly inside its transaction; no rewrite there.
        let pg = TableInfo {
            dialect: Some(crate::Dialect::Postgres),
            ..info.clone()
        };
        assert!(
            !insert
                .to_exec_sql("s", "t", &pg)
                .unwrap()
                .contains("ON CONFLICT")
        );
        // Updates and deletes are untouched.
        let update = Change::Update {
            key: vec![c("id", "1"), c("tenant", "a")].into(),
            set: vec![c("v", "1")],
        };
        assert!(
            !update
                .to_exec_sql("s", "t", &info)
                .unwrap()
                .contains("ON CONFLICT")
        );
    }

    #[test]
    fn insert_without_values_uses_defaults() {
        let change = Change::Insert { values: vec![] };
        assert_eq!(
            change.to_sql("s", "t", &pk()).unwrap(),
            "INSERT INTO \"s\".\"t\" DEFAULT VALUES"
        );
    }

    #[test]
    fn rows_without_identity_cannot_be_updated_or_deleted() {
        let none = TableInfo::default();
        assert!(
            Change::Update {
                key: RowKey::default(),
                set: vec![c("a", "1")]
            }
            .to_sql("s", "t", &none)
            .is_err()
        );
        assert!(
            Change::Delete {
                key: RowKey::default()
            }
            .to_sql("s", "t", &none)
            .is_err()
        );
    }
}
