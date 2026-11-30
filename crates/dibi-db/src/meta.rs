//! What the grid needs to know about a table before it can edit it safely: which columns exist,
//! how rows are identified, and which columns the server refuses to update.
//!
//! The CrateDB rules come from `docs/cratedb.md` and were verified against CrateDB 6.5.0.

use anyhow::{Result, bail};

use crate::{Dialect, literal};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnInfo {
    pub name: String,
    /// The server's type name, e.g. `integer`, `text_array`, `geo_point`, `object`.
    pub data_type: String,
    pub nullable: bool,
    /// `GENERATED ALWAYS AS`: computed by the server, never written.
    pub generated: bool,
}

/// How one row of a table is found again for an update or delete.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Identity {
    /// All primary key columns, by equality.
    PrimaryKey,
    /// CrateDB's auto-generated `_id`, for tables without a primary key.
    RowId,
    /// No safe way to name one row: the table is read-only in the grid.
    #[default]
    None,
}

#[derive(Clone, Debug, Default)]
pub struct TableInfo {
    pub dialect: Option<Dialect>,
    pub columns: Vec<ColumnInfo>,
    pub primary_key: Vec<String>,
    /// CrateDB routing column. Cannot be updated.
    pub clustered_by: Option<String>,
    /// CrateDB partition columns. Cannot be updated.
    pub partitioned_by: Vec<String>,
    pub identity: Identity,
}

impl TableInfo {
    pub fn column(&self, name: &str) -> Option<&ColumnInfo> {
        self.columns.iter().find(|c| c.name == name)
    }

    /// True when an existing row's value in this column cannot be changed. New rows may still set it
    /// (except generated columns).
    pub fn immutable(&self, name: &str) -> bool {
        self.primary_key.iter().any(|c| c == name)
            || self.clustered_by.as_deref() == Some(name)
            || self.partitioned_by.iter().any(|c| c == name)
            || self.column(name).is_some_and(|c| c.generated)
    }

    /// True when this column can never be written, not even on insert.
    pub fn generated(&self, name: &str) -> bool {
        self.column(name).is_some_and(|c| c.generated)
    }

    /// Whether the cell text can be written back without loss.
    ///
    /// CrateDB prints arrays without escaping quotes or backslashes, so an edit of an array cell could
    /// silently change its elements. Until arrays are read as JSON they are read-only on existing rows.
    pub fn lossy_text(&self, name: &str) -> bool {
        self.column(name)
            .is_some_and(|c| c.data_type.ends_with("_array"))
    }

    /// The SQL expression that writes `value` into column `name`.
    pub fn value_sql(&self, name: &str, value: &Option<String>) -> Result<String> {
        let Some(text) = value else {
            return Ok("NULL".into());
        };
        let data_type = self.column(name).map_or("", |c| c.data_type.as_str());
        value_sql(data_type, text)
    }
}

/// Renders text as SQL for a column of `data_type`. Plain scalars are quoted literals the server
/// coerces; the types below do not accept their own display form, so they get explicit syntax.
pub fn value_sql(data_type: &str, text: &str) -> Result<String> {
    match data_type {
        "geo_point" => geo_point(text),
        "geo_shape" => {
            // GeoJSON must be cast through object; WKT is accepted as a plain literal.
            if text.trim_start().starts_with('{') {
                Ok(format!("{}::object", literal(text)))
            } else {
                Ok(literal(text))
            }
        }
        "float_vector" => float_vector(text),
        t if t.ends_with("_array") => array(t.trim_end_matches("_array"), text),
        _ => Ok(literal(text)),
    }
}

/// A CrateDB `float_vector` prints like an array (`{"1.0","2.0"}`) but refuses that text back; it takes an array
/// constructor. The bracket form `[1, 2]` is accepted as well, since that is how vectors are usually written.
fn float_vector(text: &str) -> Result<String> {
    let trimmed = text.trim();
    match trimmed.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
        Some(inner) => array("double precision", &format!("{{{inner}}}")),
        None => array("double precision", trimmed),
    }
}

/// `(x,y)` (the display form) or `[x, y]` -> `'POINT (x y)'`.
fn geo_point(text: &str) -> Result<String> {
    let trimmed = text.trim();
    if trimmed.to_ascii_uppercase().starts_with("POINT") {
        return Ok(literal(trimmed));
    }
    let inner = trimmed
        .strip_prefix('(')
        .and_then(|t| t.strip_suffix(')'))
        .or_else(|| trimmed.strip_prefix('[').and_then(|t| t.strip_suffix(']')));
    let Some(inner) = inner else {
        bail!("geo_point must look like (x,y) or [x, y]");
    };
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    let (Some(x), Some(y), None) = (parts.first(), parts.get(1), parts.get(2)) else {
        bail!("geo_point needs exactly two numbers");
    };
    x.parse::<f64>()
        .map_err(|_| anyhow::anyhow!("geo_point x is not a number: {x}"))?;
    y.parse::<f64>()
        .map_err(|_| anyhow::anyhow!("geo_point y is not a number: {y}"))?;
    Ok(format!("'POINT ({x} {y})'"))
}

/// The CrateDB array display form `{"a","b",NULL}` -> `ARRAY['a','b',NULL]`.
///
/// CrateDB does not accept its own array text as a literal, so the elements are rebuilt as a constructor.
fn array(element_type: &str, text: &str) -> Result<String> {
    let trimmed = text.trim();
    let Some(inner) = trimmed.strip_prefix('{').and_then(|t| t.strip_suffix('}')) else {
        bail!("an array looks like {{\"a\",\"b\"}}; use {{}} for an empty array");
    };
    if inner.trim().is_empty() {
        return Ok("[]".into());
    }
    let numeric = matches!(
        element_type,
        "integer" | "bigint" | "smallint" | "real" | "double precision" | "boolean"
    );
    let mut parts = Vec::new();
    let mut rest = inner.trim();
    loop {
        let (element, after) = if let Some(quoted) = rest.strip_prefix('"') {
            // An element ends at the first quote that is followed by a comma or the end.
            let mut end = None;
            for (i, _) in quoted.match_indices('"') {
                let tail = &quoted[i + 1..];
                if tail.is_empty() || tail.starts_with(',') {
                    end = Some(i);
                    break;
                }
            }
            let Some(end) = end else {
                bail!("unterminated quote in array")
            };
            (Some(&quoted[..end]), &quoted[end + 1..])
        } else {
            let end = rest.find(',').unwrap_or(rest.len());
            let word = rest[..end].trim();
            (
                if word.eq_ignore_ascii_case("null") {
                    None
                } else {
                    Some(word)
                },
                &rest[end..],
            )
        };
        parts.push(match element {
            None => "NULL".to_string(),
            Some(e) if numeric && plain_number(e) => e.to_string(),
            Some(e) if numeric && matches!(e, "t" | "f" | "true" | "false") => {
                (e == "t" || e == "true").to_string()
            }
            Some(e) => literal(e),
        });
        match after.strip_prefix(',') {
            Some(next) => rest = next.trim_start(),
            None if after.trim().is_empty() => break,
            None => bail!("unexpected text after an array element"),
        }
    }
    Ok(format!("ARRAY[{}]", parts.join(", ")))
}

/// Digits only, with sign, point and exponent. Rust also parses `inf` and `nan`, which are not SQL numbers.
fn plain_number(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b))
        && text.parse::<f64>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_float_vector_is_written_as_an_array_from_either_form() {
        assert_eq!(
            value_sql("float_vector", "{\"1.0\",\"2.5\",\"3.0\"}").unwrap(),
            "ARRAY[1.0, 2.5, 3.0]"
        );
        assert_eq!(
            value_sql("float_vector", "[1, 2.5, -3e2]").unwrap(),
            "ARRAY[1, 2.5, -3e2]"
        );
        // Not a number: the server answers with its own message, nothing is spliced into the SQL.
        assert_eq!(
            value_sql("float_vector", "[1, x'); DROP TABLE t; --]").unwrap(),
            "ARRAY[1, 'x''); DROP TABLE t; --']"
        );
        assert!(value_sql("float_vector", "1,2").is_err());
    }

    #[test]
    fn scalars_are_quoted_literals() {
        assert_eq!(value_sql("integer", "12").unwrap(), "'12'");
        assert_eq!(value_sql("text", "o'neil").unwrap(), "'o''neil'");
    }

    #[test]
    fn geo_point_display_form_becomes_wkt() {
        assert_eq!(
            value_sql("geo_point", "(10.5,20.5)").unwrap(),
            "'POINT (10.5 20.5)'"
        );
        assert_eq!(
            value_sql("geo_point", "[10.5, 20.5]").unwrap(),
            "'POINT (10.5 20.5)'"
        );
        assert_eq!(
            value_sql("geo_point", "POINT (1 2)").unwrap(),
            "'POINT (1 2)'"
        );
        assert!(value_sql("geo_point", "(1,2,3)").is_err());
        assert!(value_sql("geo_point", "(a,b)").is_err());
        assert!(value_sql("geo_point", "1,2'; DROP TABLE t; --").is_err());
    }

    #[test]
    fn geo_shape_geojson_is_cast_through_object() {
        assert_eq!(
            value_sql("geo_shape", r#"{"type":"Point","coordinates":[1,2]}"#).unwrap(),
            r#"'{"type":"Point","coordinates":[1,2]}'::object"#
        );
        assert_eq!(
            value_sql("geo_shape", "POINT (1 2)").unwrap(),
            "'POINT (1 2)'"
        );
    }

    #[test]
    fn arrays_are_rebuilt_as_constructors() {
        assert_eq!(
            value_sql("text_array", r#"{"a","b c",NULL}"#).unwrap(),
            "ARRAY['a', 'b c', NULL]"
        );
        assert_eq!(value_sql("text_array", "{}").unwrap(), "[]");
        assert_eq!(
            value_sql("integer_array", r#"{"1","2"}"#).unwrap(),
            "ARRAY[1, 2]"
        );
        assert_eq!(value_sql("integer_array", "{1,2}").unwrap(), "ARRAY[1, 2]");
        assert_eq!(
            value_sql("text_array", r#"{"it's","c,d"}"#).unwrap(),
            "ARRAY['it''s', 'c,d']"
        );
    }

    #[test]
    fn array_text_cannot_inject_sql() {
        assert_eq!(
            value_sql("integer_array", "{inf,nan}").unwrap(),
            "ARRAY['inf', 'nan']"
        );
        // The element is quoted as a literal, so the statement text stays one expression.
        let sql = value_sql("text_array", r#"{"x'); DROP TABLE t; --"}"#).unwrap();
        assert_eq!(sql, "ARRAY['x''); DROP TABLE t; --']");
        // Non-numeric text in a numeric array falls back to a quoted literal, never raw SQL.
        let sql = value_sql("integer_array", r#"{"1) , (SELECT 1"}"#).unwrap();
        assert!(sql.contains("'1) , (SELECT 1'"), "{sql}");
        assert!(value_sql("text_array", "not an array").is_err());
        assert!(value_sql("text_array", r#"{"a" junk}"#).is_err());
    }

    #[test]
    fn immutable_columns_follow_the_server_rules() {
        let info = TableInfo {
            columns: vec![
                ColumnInfo {
                    name: "id".into(),
                    data_type: "integer".into(),
                    nullable: false,
                    generated: false,
                },
                ColumnInfo {
                    name: "g".into(),
                    data_type: "text".into(),
                    nullable: true,
                    generated: true,
                },
                ColumnInfo {
                    name: "n".into(),
                    data_type: "text".into(),
                    nullable: true,
                    generated: false,
                },
                ColumnInfo {
                    name: "t".into(),
                    data_type: "text_array".into(),
                    nullable: true,
                    generated: false,
                },
            ],
            primary_key: vec!["id".into()],
            clustered_by: Some("n".into()),
            ..Default::default()
        };
        assert!(info.immutable("id") && info.immutable("g") && info.immutable("n"));
        assert!(!info.immutable("t"));
        assert!(info.generated("g") && !info.generated("id"));
        assert!(info.lossy_text("t") && !info.lossy_text("n"));
    }
}
