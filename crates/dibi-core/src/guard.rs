//! Spotting statements that are easy to type and hard to undo, before they run.
//!
//! Safe mode is per connection and the user may have it off; this check is about the *statement*: an `UPDATE`
//! or `DELETE` without `WHERE` rewrites every row, a `TRUNCATE` or `DROP` removes data for good. The editor shows
//! the [`Risk`]s and asks, whatever the connection's mode.
//!
//! The scanner reads SQL the way the server does for this purpose: comments, string literals, quoted
//! identifiers and `$$` bodies produce no words, so `DELETE FROM "where"` and `SELECT 'DELETE FROM t'` are
//! judged by what they are. It is a safety net, not a parser: when in doubt it stays silent only if the text
//! clearly is not a risk, and an odd statement can still be run after one extra click.

/// Why a statement deserves a second look.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Risk {
    /// `DELETE` with no `WHERE` at the top level: every row goes.
    DeleteWithoutWhere,
    /// `UPDATE` with no `WHERE` at the top level: every row changes.
    UpdateWithoutWhere,
    /// `TRUNCATE`: every row goes, and it cannot be rolled back on every engine.
    Truncate,
    /// `DROP <kind>`, e.g. `Drop("TABLE")`.
    Drop(String),
}

impl Risk {
    /// One line for the confirmation dialog.
    pub fn message(&self) -> String {
        match self {
            Risk::DeleteWithoutWhere => "DELETE without WHERE removes every row".into(),
            Risk::UpdateWithoutWhere => "UPDATE without WHERE changes every row".into(),
            Risk::Truncate => "TRUNCATE removes every row".into(),
            Risk::Drop(kind) => format!("DROP {kind} removes it and its data"),
        }
    }
}

/// A keyword or name found outside strings and comments, upper-cased, with its parenthesis depth.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    pub text: String,
    pub depth: usize,
}

/// Every risk in the text, one entry per risky statement, in order.
pub fn analyze(sql: &str) -> Vec<Risk> {
    statements(sql)
        .iter()
        .filter_map(|words| classify(words))
        .collect()
}

/// The decision for one statement.
fn classify(words: &[Word]) -> Option<Risk> {
    let first = words.first()?.text.as_str();
    // `WITH x AS (...) DELETE ...`: the statement is what follows the CTEs, at the top level.
    let (verb, from) = if first == "WITH" {
        let at = words.iter().position(|w| {
            w.depth == 0 && matches!(w.text.as_str(), "DELETE" | "UPDATE" | "INSERT" | "SELECT")
        })?;
        (words[at].text.as_str(), at)
    } else {
        (first, 0)
    };
    let filtered = words[from..]
        .iter()
        .any(|w| w.depth == 0 && w.text == "WHERE");
    match verb {
        "DELETE" if !filtered => Some(Risk::DeleteWithoutWhere),
        "UPDATE" if !filtered => Some(Risk::UpdateWithoutWhere),
        _ => objects(words),
    }
}

/// Statements that remove whole objects or all rows.
///
/// TODO(human): decide the policy. `DELETE`/`UPDATE` without `WHERE` are handled above; this function judges
/// `TRUNCATE`, `DROP` and anything else that is destructive on purpose. Return `Some(Risk::Truncate)` or
/// `Some(Risk::Drop(kind))` for what should stop the user, `None` for what should run without a question.
/// Things to weigh: is `DROP INDEX` or `DROP VIEW` as serious as `DROP TABLE`? Should `DROP ... IF EXISTS` be
/// quieter? CrateDB also has `DROP SNAPSHOT` and `DROP BLOB TABLE`; `ALTER TABLE ... DROP COLUMN` loses data
/// too. `words[0]` is the verb and `words[1]` the kind (`TABLE`, `SCHEMA`, `DATABASE`, ...).
fn objects(_words: &[Word]) -> Option<Risk> {
    None
}

/// Splits the text into statements (at `;` outside strings and comments) and each into its words.
pub fn statements(sql: &str) -> Vec<Vec<Word>> {
    let chars: Vec<char> = sql.chars().collect();
    let mut out: Vec<Vec<Word>> = Vec::new();
    let mut current: Vec<Word> = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\'' => i = skip_quoted(&chars, i, '\''),
            '"' => i = skip_quoted(&chars, i, '"'),
            '-' if chars.get(i + 1) == Some(&'-') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'*') => i = skip_block_comment(&chars, i),
            '$' => match dollar_tag(&chars, i) {
                Some(tag) => i = skip_dollar_body(&chars, i, &tag),
                None => i += 1,
            },
            '(' => {
                depth += 1;
                i += 1;
            }
            ')' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            ';' => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
                depth = 0;
                i += 1;
            }
            c if c.is_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '$')
                {
                    i += 1;
                }
                let text: String = chars[start..i].iter().collect();
                current.push(Word {
                    text: text.to_uppercase(),
                    depth,
                });
            }
            _ => i += 1,
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Index just after the closing quote (a doubled quote is an escaped one); the end if it never closes.
fn skip_quoted(chars: &[char], start: usize, quote: char) -> usize {
    let mut i = start + 1;
    while i < chars.len() {
        if chars[i] == quote {
            if chars.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    chars.len()
}

/// PostgreSQL block comments nest.
fn skip_block_comment(chars: &[char], start: usize) -> usize {
    let (mut i, mut depth) = (start, 0usize);
    while i < chars.len() {
        if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
            depth += 1;
            i += 2;
        } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            i += 1;
        }
    }
    chars.len()
}

/// `$$` or `$tag$` at `start`, as the full opening text.
fn dollar_tag(chars: &[char], start: usize) -> Option<String> {
    let mut i = start + 1;
    while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
        i += 1;
    }
    (chars.get(i) == Some(&'$')).then(|| chars[start..=i].iter().collect())
}

fn skip_dollar_body(chars: &[char], start: usize, tag: &str) -> usize {
    let tag: Vec<char> = tag.chars().collect();
    let mut i = start + tag.len();
    while i + tag.len() <= chars.len() {
        if chars[i..i + tag.len()] == tag[..] {
            return i + tag.len();
        }
        i += 1;
    }
    chars.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_and_update_without_where_are_risks() {
        assert_eq!(analyze("DELETE FROM users"), [Risk::DeleteWithoutWhere]);
        assert_eq!(
            analyze("update users set a = 1"),
            [Risk::UpdateWithoutWhere]
        );
        assert_eq!(analyze("DELETE FROM users WHERE id = 1"), []);
        assert_eq!(analyze("UPDATE users SET a = 1 WHERE id = 1"), []);
    }

    #[test]
    fn a_where_inside_a_subquery_does_not_count() {
        assert_eq!(
            analyze("UPDATE t SET a = (SELECT b FROM u WHERE u.id = 1)"),
            [Risk::UpdateWithoutWhere]
        );
        assert_eq!(analyze("DELETE FROM t USING u WHERE t.id = u.id"), []);
    }

    #[test]
    fn strings_comments_identifiers_and_dollar_bodies_are_not_statements() {
        assert_eq!(analyze("SELECT 'DELETE FROM t'"), []);
        assert_eq!(analyze("-- DELETE FROM t\nSELECT 1"), []);
        assert_eq!(
            analyze("/* DELETE FROM t /* nested */ still comment */ SELECT 1"),
            []
        );
        assert_eq!(analyze("SELECT $$DELETE FROM t$$, $q$ UPDATE x $q$"), []);
        // A table named "where" is not a WHERE clause.
        assert_eq!(
            analyze(r#"DELETE FROM "where""#),
            [Risk::DeleteWithoutWhere]
        );
        // An escaped quote does not end the string early.
        assert_eq!(analyze("SELECT 'it''s; DELETE FROM t'"), []);
    }

    #[test]
    fn each_statement_is_judged_alone() {
        let risks =
            analyze("DELETE FROM a WHERE x = 1; UPDATE b SET y = 2; SELECT 1; DELETE FROM c;");
        assert_eq!(risks, [Risk::UpdateWithoutWhere, Risk::DeleteWithoutWhere]);
    }

    #[test]
    fn common_table_expressions_are_looked_through() {
        assert_eq!(
            analyze("WITH old AS (SELECT id FROM t WHERE a) DELETE FROM t"),
            [Risk::DeleteWithoutWhere]
        );
        assert_eq!(
            analyze("WITH x AS (SELECT 1) SELECT * FROM x WHERE true"),
            []
        );
        assert_eq!(
            analyze("WITH x AS (SELECT 1) DELETE FROM t WHERE id IN (SELECT * FROM x)"),
            []
        );
    }

    #[test]
    fn selects_and_inserts_are_never_flagged_even_with_update_in_them() {
        assert_eq!(analyze("SELECT * FROM t FOR UPDATE"), []);
        assert_eq!(
            analyze("INSERT INTO t VALUES (1) ON CONFLICT (id) DO UPDATE SET a = 2"),
            []
        );
    }

    #[test]
    fn empty_and_unterminated_input_is_quiet() {
        assert_eq!(analyze(""), []);
        assert_eq!(analyze(" ; ; "), []);
        assert_eq!(analyze("SELECT 'never closed"), []);
        assert_eq!(analyze("/* never closed DELETE FROM t"), []);
    }

    #[test]
    fn messages_name_the_danger() {
        assert!(Risk::DeleteWithoutWhere.message().contains("every row"));
        assert!(Risk::Drop("TABLE".into()).message().contains("DROP TABLE"));
    }
}
