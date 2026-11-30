//! Syntax highlighting for the SQL editor: a small tokenizer and the colours for it. No highlighting library is
//! linked; SQL needs only keywords, strings, numbers, comments and quoted names told apart.

use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{Color32, FontId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Keyword,
    /// An identifier directly followed by `(`.
    Function,
    String,
    Number,
    Comment,
    /// `"quoted name"`.
    Quoted,
    /// Everything else: names, operators, whitespace.
    Plain,
}

const KEYWORDS: &[&str] = &[
    "add",
    "all",
    "alter",
    "analyze",
    "and",
    "any",
    "as",
    "asc",
    "begin",
    "between",
    "by",
    "case",
    "cast",
    "check",
    "column",
    "commit",
    "constraint",
    "copy",
    "create",
    "cross",
    "default",
    "delete",
    "desc",
    "distinct",
    "drop",
    "else",
    "end",
    "except",
    "exists",
    "explain",
    "false",
    "fetch",
    "filter",
    "first",
    "foreign",
    "from",
    "full",
    "function",
    "grant",
    "group",
    "having",
    "ilike",
    "in",
    "index",
    "inner",
    "insert",
    "intersect",
    "into",
    "is",
    "join",
    "key",
    "last",
    "left",
    "like",
    "limit",
    "match",
    "natural",
    "not",
    "null",
    "nulls",
    "offset",
    "on",
    "or",
    "order",
    "outer",
    "over",
    "partition",
    "primary",
    "procedure",
    "range",
    "recursive",
    "references",
    "refresh",
    "replace",
    "returning",
    "returns",
    "revoke",
    "right",
    "rollback",
    "row",
    "rows",
    "schema",
    "select",
    "set",
    "show",
    "table",
    "then",
    "to",
    "true",
    "truncate",
    "union",
    "unique",
    "update",
    "using",
    "values",
    "view",
    "when",
    "where",
    "window",
    "with",
];

fn is_keyword(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    KEYWORDS.binary_search(&lower.as_str()).is_ok()
}

/// Splits `text` into runs of one [`Kind`]. The runs cover the whole text, in order, so they can be laid out as is.
pub fn tokenize(text: &str) -> Vec<(Kind, &str)> {
    let bytes = text.as_bytes();
    // (kind, start, end) of every token; plain runs are merged afterwards.
    let mut spans: Vec<(Kind, usize, usize)> = Vec::new();
    let mut i = 0;
    let push = |spans: &mut Vec<(Kind, usize, usize)>, kind: Kind, start: usize, end: usize| {
        if end > start {
            spans.push((kind, start, end));
        }
    };
    while i < bytes.len() {
        let start = i;
        let c = bytes[i];
        match c {
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                push(&mut spans, Kind::Comment, start, i);
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                push(&mut spans, Kind::Comment, start, i);
            }
            b'\'' | b'"' => {
                i += 1;
                // A doubled quote is an escaped quote, not the end.
                while i < bytes.len() {
                    if bytes[i] == c {
                        if bytes.get(i + 1) == Some(&c) {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                push(
                    &mut spans,
                    if c == b'\'' {
                        Kind::String
                    } else {
                        Kind::Quoted
                    },
                    start,
                    i,
                );
            }
            b'0'..=b'9' => {
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.') {
                    i += 1;
                }
                push(&mut spans, Kind::Number, start, i);
            }
            c if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 => {
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] >= 0x80)
                {
                    i += 1;
                }
                let word = &text[start..i];
                let kind = if is_keyword(word) {
                    Kind::Keyword
                } else if bytes.get(i) == Some(&b'(') {
                    Kind::Function
                } else {
                    Kind::Plain
                };
                push(&mut spans, kind, start, i);
            }
            _ => {
                // One character at a time (a multi-byte one is consumed whole above for names).
                i += text[i..].chars().next().map_or(1, char::len_utf8);
                push(&mut spans, Kind::Plain, start, i);
            }
        }
    }
    let mut out: Vec<(Kind, &str)> = Vec::with_capacity(spans.len());
    let mut run: Option<(usize, usize)> = None; // the plain run being built
    for (kind, start, end) in spans {
        if kind == Kind::Plain {
            run = Some(match run {
                Some((from, _)) => (from, end),
                None => (start, end),
            });
        } else {
            if let Some((from, to)) = run.take() {
                out.push((Kind::Plain, &text[from..to]));
            }
            out.push((kind, &text[start..end]));
        }
    }
    if let Some((from, to)) = run {
        out.push((Kind::Plain, &text[from..to]));
    }
    out
}

fn color(kind: Kind, dark: bool) -> Option<Color32> {
    // None keeps the editor's normal text colour.
    Some(match (kind, dark) {
        (Kind::Plain, _) => return None,
        (Kind::Keyword, true) => Color32::from_rgb(86, 156, 214),
        (Kind::Keyword, false) => Color32::from_rgb(0, 92, 197),
        (Kind::Function, true) => Color32::from_rgb(220, 220, 170),
        (Kind::Function, false) => Color32::from_rgb(121, 94, 38),
        (Kind::String, true) => Color32::from_rgb(206, 145, 120),
        (Kind::String, false) => Color32::from_rgb(163, 21, 21),
        (Kind::Number, true) => Color32::from_rgb(181, 206, 168),
        (Kind::Number, false) => Color32::from_rgb(9, 134, 88),
        (Kind::Comment, true) => Color32::from_rgb(106, 153, 85),
        (Kind::Comment, false) => Color32::from_rgb(0, 128, 0),
        (Kind::Quoted, true) => Color32::from_rgb(78, 201, 176),
        (Kind::Quoted, false) => Color32::from_rgb(38, 127, 153),
    })
}

/// The text as a layout job with each token in its colour.
pub fn layout_job(text: &str, font: FontId, normal: Color32, dark: bool) -> LayoutJob {
    let mut job = LayoutJob::default();
    for (kind, run) in tokenize(text) {
        let format = TextFormat {
            font_id: font.clone(),
            color: color(kind, dark).unwrap_or(normal),
            ..Default::default()
        };
        job.append(run, 0.0, format);
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<(Kind, String)> {
        tokenize(text)
            .into_iter()
            .filter(|(k, _)| *k != Kind::Plain)
            .map(|(k, r)| (k, r.to_string()))
            .collect()
    }

    #[test]
    fn the_keyword_table_is_sorted_for_binary_search() {
        let mut sorted = KEYWORDS.to_vec();
        sorted.sort_unstable();
        assert_eq!(KEYWORDS, sorted.as_slice());
    }

    #[test]
    fn a_select_is_taken_apart() {
        assert_eq!(
            kinds("SELECT count(*), 'it''s', 42 FROM \"My Table\" -- all\nWHERE x IS NULL"),
            vec![
                (Kind::Keyword, "SELECT".into()),
                (Kind::Function, "count".into()),
                (Kind::String, "'it''s'".into()),
                (Kind::Number, "42".into()),
                (Kind::Keyword, "FROM".into()),
                (Kind::Quoted, "\"My Table\"".into()),
                (Kind::Comment, "-- all".into()),
                (Kind::Keyword, "WHERE".into()),
                (Kind::Keyword, "IS".into()),
                (Kind::Keyword, "NULL".into()),
            ]
        );
    }

    #[test]
    fn keywords_are_case_insensitive_and_names_that_contain_them_are_not_keywords() {
        assert_eq!(
            kinds("select Select SELECT"),
            vec![
                (Kind::Keyword, "select".into()),
                (Kind::Keyword, "Select".into()),
                (Kind::Keyword, "SELECT".into())
            ]
        );
        assert!(kinds("selection order_id fromage").is_empty());
    }

    #[test]
    fn comments_and_unterminated_strings_run_to_where_they_must() {
        assert_eq!(
            kinds("a /* b ; c */ d"),
            vec![(Kind::Comment, "/* b ; c */".into())]
        );
        assert_eq!(
            kinds("x /* never closed"),
            vec![(Kind::Comment, "/* never closed".into())]
        );
        assert_eq!(
            kinds("x = 'never closed"),
            vec![(Kind::String, "'never closed".into())]
        );
        // A semicolon inside a string is not special here, nor does it hide the keyword after the string.
        assert_eq!(
            kinds("'a;b' FROM"),
            vec![
                (Kind::String, "'a;b'".into()),
                (Kind::Keyword, "FROM".into())
            ]
        );
    }

    #[test]
    fn the_runs_always_cover_the_whole_text_even_with_multibyte_characters() {
        for text in [
            "",
            "SELECT 'héllo wörld' AS \"naïve\" -- ünï\n",
            "日本語 SELECT 1",
            "   \n\t",
            "a<>b;;(,)",
            "'",
            "\"",
            "/*",
            "-",
        ] {
            let joined: String = tokenize(text).into_iter().map(|(_, r)| r).collect();
            assert_eq!(joined, text);
        }
    }

    #[test]
    fn a_big_script_is_tokenized_quickly() {
        let script = "SELECT a, b FROM t WHERE c = 'x' AND d > 10; -- note\n".repeat(20_000);
        let started = std::time::Instant::now();
        let n = tokenize(&script).len();
        assert!(n > 100_000);
        assert!(
            started.elapsed().as_millis() < 500,
            "{:?}",
            started.elapsed()
        );
    }
}
