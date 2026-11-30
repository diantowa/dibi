//! Turning rows into files or clipboard text: CSV, TSV, JSON and `INSERT` statements.
//!
//! Each format is an [`Exporter`]. A caller picks one from [`exporters`] and never names a format, so a new
//! one (XML, Markdown, HTML) is one new type and one line in the list; nothing that exports changes.
//!
//! Rows arrive as an iterator and leave through `Write`, one row at a time. A million-row export therefore
//! needs the memory of one row, not of the result, as soon as the caller can supply rows as they are read.
//! Cells are text (`None` is SQL NULL), exactly as the grid holds them.

use std::io::{self, Write};

/// A row as the grid holds it: text cells, `None` for NULL.
pub type Row<'a> = &'a [Option<String>];

/// One output format.
pub trait Exporter {
    /// Shown in the UI, e.g. "CSV".
    fn name(&self) -> &'static str;
    /// File extension without the dot.
    fn extension(&self) -> &'static str;
    /// Writes the whole export. `table` names the source (the target of `INSERT`s, a label elsewhere).
    fn write(
        &self,
        table: &str,
        columns: &[String],
        rows: &mut dyn Iterator<Item = Row<'_>>,
        out: &mut dyn Write,
    ) -> io::Result<()>;
}

/// Every format, in the order the UI lists them.
pub fn exporters() -> Vec<Box<dyn Exporter>> {
    vec![
        Box::new(Csv::comma()),
        Box::new(Csv::tab()),
        Box::new(Json),
        Box::new(SqlInsert),
    ]
}

/// The exporter with this file extension.
pub fn by_extension(extension: &str) -> Option<Box<dyn Exporter>> {
    exporters()
        .into_iter()
        .find(|e| e.extension().eq_ignore_ascii_case(extension))
}

/// The whole export as a `String` (clipboard). Prefer `write` with a file for big results.
pub fn to_string(
    exporter: &dyn Exporter,
    table: &str,
    columns: &[String],
    rows: &mut dyn Iterator<Item = Row<'_>>,
) -> String {
    let mut out = Vec::new();
    // Writing into a `Vec` cannot fail, and every exporter writes valid UTF-8.
    let _ = exporter.write(table, columns, rows, &mut out);
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------------------------------------------
// CSV and TSV
// ---------------------------------------------------------------------------------------------------------------

/// Delimited text (RFC 4180 for commas). NULL is an empty field and an empty string is `""`, so the two can
/// be told apart again by a reader that cares. A tab-separated file quotes the same way.
pub struct Csv {
    delimiter: char,
    name: &'static str,
    extension: &'static str,
}

impl Csv {
    pub fn comma() -> Self {
        Self {
            delimiter: ',',
            name: "CSV",
            extension: "csv",
        }
    }

    pub fn tab() -> Self {
        Self {
            delimiter: '\t',
            name: "TSV",
            extension: "tsv",
        }
    }

    fn field(&self, value: Option<&str>) -> String {
        match value {
            None => String::new(),
            Some("") => "\"\"".to_string(),
            Some(text) => {
                let needs_quotes = text
                    .chars()
                    .any(|c| c == self.delimiter || c == '"' || c == '\n' || c == '\r');
                if needs_quotes {
                    format!("\"{}\"", text.replace('"', "\"\""))
                } else {
                    text.to_string()
                }
            }
        }
    }

    fn line<'a>(&self, cells: impl Iterator<Item = Option<&'a str>>) -> String {
        let sep = self.delimiter.to_string();
        cells.map(|c| self.field(c)).collect::<Vec<_>>().join(&sep)
    }
}

impl Exporter for Csv {
    fn name(&self) -> &'static str {
        self.name
    }

    fn extension(&self) -> &'static str {
        self.extension
    }

    fn write(
        &self,
        _table: &str,
        columns: &[String],
        rows: &mut dyn Iterator<Item = Row<'_>>,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        writeln!(
            out,
            "{}",
            self.line(columns.iter().map(|c| Some(c.as_str())))
        )?;
        for row in rows {
            writeln!(out, "{}", self.line(row.iter().map(|c| c.as_deref())))?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------------------------------------------

/// An array of objects, one per row. Cells are text, so every value is a JSON string except NULL, which is
/// `null`: the grid does not know column types, and guessing "looks like a number" would turn the text `007`
/// into `7`.
pub struct Json;

/// A JSON string literal: quotes, backslashes and control characters escaped.
pub fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

impl Exporter for Json {
    fn name(&self) -> &'static str {
        "JSON"
    }

    fn extension(&self) -> &'static str {
        "json"
    }

    fn write(
        &self,
        _table: &str,
        columns: &[String],
        rows: &mut dyn Iterator<Item = Row<'_>>,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        write!(out, "[")?;
        let names: Vec<String> = columns.iter().map(|c| json_string(c)).collect();
        for (n, row) in rows.enumerate() {
            write!(out, "{}\n  {{", if n == 0 { "" } else { "," })?;
            for (i, name) in names.iter().enumerate() {
                let value = row
                    .get(i)
                    .and_then(|c| c.as_deref())
                    .map_or("null".to_string(), json_string);
                write!(out, "{}{name}: {value}", if i == 0 { "" } else { ", " })?;
            }
            write!(out, "}}")?;
        }
        writeln!(out, "\n]")
    }
}

// ---------------------------------------------------------------------------------------------------------------
// INSERT statements
// ---------------------------------------------------------------------------------------------------------------

/// One `INSERT` per row. Names go through `quote_ident` and values through `literal`, like every statement
/// DiBi generates, so the output is safe to run even when a cell contains `'; DROP TABLE x; --`.
pub struct SqlInsert;

impl Exporter for SqlInsert {
    fn name(&self) -> &'static str {
        "SQL INSERT"
    }

    fn extension(&self) -> &'static str {
        "sql"
    }

    fn write(
        &self,
        table: &str,
        columns: &[String],
        rows: &mut dyn Iterator<Item = Row<'_>>,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        let target = qualified(table);
        let names = columns
            .iter()
            .map(|c| dibi_db::quote_ident(c))
            .collect::<Vec<_>>()
            .join(", ");
        for row in rows {
            let values = (0..columns.len())
                .map(|i| dibi_db::value_literal(row.get(i).unwrap_or(&None)))
                .collect::<Vec<_>>()
                .join(", ");
            writeln!(out, "INSERT INTO {target} ({names}) VALUES ({values});")?;
        }
        Ok(())
    }
}

/// `schema.table` as `"schema"."table"`; a name without a dot is just quoted. A table whose own name contains
/// a dot is rare enough that the split is the lesser evil, and the quotes keep either reading valid SQL.
fn qualified(table: &str) -> String {
    match table.split_once('.') {
        Some((schema, name)) => format!(
            "{}.{}",
            dibi_db::quote_ident(schema),
            dibi_db::quote_ident(name)
        ),
        None => dibi_db::quote_ident(table),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cols() -> Vec<String> {
        vec!["id".into(), "note".into()]
    }

    fn data() -> Vec<Vec<Option<String>>> {
        vec![
            vec![Some("1".into()), Some("plain".into())],
            vec![Some("2".into()), Some("with, comma and \"quote\"".into())],
            vec![Some("3".into()), None],
            vec![Some("4".into()), Some(String::new())],
            vec![Some("5".into()), Some("two\nlines".into())],
        ]
    }

    fn run(e: &dyn Exporter, table: &str) -> String {
        let rows = data();
        to_string(e, table, &cols(), &mut rows.iter().map(|r| r.as_slice()))
    }

    #[test]
    fn csv_quotes_only_when_needed_and_tells_null_from_empty() {
        let text = run(&Csv::comma(), "t");
        let lines: Vec<&str> = text.split('\n').collect();
        assert_eq!(lines[0], "id,note");
        assert_eq!(lines[1], "1,plain");
        assert_eq!(lines[2], "2,\"with, comma and \"\"quote\"\"\"");
        assert_eq!(lines[3], "3,", "NULL is an empty field");
        assert_eq!(
            lines[4], "4,\"\"",
            "an empty string is a quoted empty field"
        );
        assert_eq!(lines[5], "5,\"two");
        assert_eq!(lines[6], "lines\"");
    }

    #[test]
    fn tsv_only_quotes_for_tabs_not_commas() {
        let rows = [vec![Some("a,b".to_string()), Some("c\td".to_string())]];
        let text = to_string(
            &Csv::tab(),
            "t",
            &cols(),
            &mut rows.iter().map(|r| r.as_slice()),
        );
        assert_eq!(text, "id\tnote\na,b\t\"c\td\"\n");
    }

    #[test]
    fn json_is_valid_and_escapes_control_characters() {
        let text = run(&Json, "t");
        assert!(text.starts_with("[\n  {\"id\": \"1\", \"note\": \"plain\"},"));
        assert!(text.contains("\"note\": null"));
        assert!(text.contains("\"note\": \"\""));
        assert!(text.contains("two\\nlines"));
        assert!(text.contains("\\\"quote\\\""));
        assert!(text.ends_with("}\n]\n"));
        assert_eq!(json_string("\u{1}"), "\"\\u0001\"");
    }

    #[test]
    fn json_with_no_rows_is_an_empty_array() {
        let none: Vec<Vec<Option<String>>> = vec![];
        let text = to_string(&Json, "t", &cols(), &mut none.iter().map(|r| r.as_slice()));
        assert_eq!(text, "[\n]\n");
    }

    #[test]
    fn insert_statements_quote_names_and_values() {
        let rows = [
            vec![Some("1".to_string()), Some("o'brien".to_string())],
            vec![Some("2".to_string()), None],
        ];
        let text = to_string(
            &SqlInsert,
            "doc.people",
            &["id".to_string(), "na\"me".to_string()],
            &mut rows.iter().map(|r| r.as_slice()),
        );
        assert_eq!(
            text,
            "INSERT INTO \"doc\".\"people\" (\"id\", \"na\"\"me\") VALUES ('1', 'o''brien');\n\
             INSERT INTO \"doc\".\"people\" (\"id\", \"na\"\"me\") VALUES ('2', NULL);\n"
        );
    }

    #[test]
    fn a_short_row_is_padded_with_null_not_a_panic() {
        let rows = [vec![Some("1".to_string())]];
        let text = to_string(
            &SqlInsert,
            "t",
            &cols(),
            &mut rows.iter().map(|r| r.as_slice()),
        );
        assert!(text.contains("VALUES ('1', NULL)"));
        let csv = to_string(
            &Csv::comma(),
            "t",
            &cols(),
            &mut rows.iter().map(|r| r.as_slice()),
        );
        assert!(csv.ends_with("1\n"));
    }

    #[test]
    fn formats_are_found_by_extension() {
        for e in exporters() {
            assert_eq!(by_extension(e.extension()).unwrap().name(), e.name());
        }
        assert!(by_extension("CSV").is_some());
        assert!(by_extension("xlsx").is_none());
    }
}
