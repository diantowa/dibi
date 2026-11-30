//! The filter box above a table: a `WHERE` condition the user types.
//!
//! It is the user's own SQL, run against their own database, so this is a guard against accidents rather
//! than a security boundary (the SQL editor can run anything). A condition is wrapped as `WHERE (<condition>)`
//! into a statement that is sent as one message, which on PostgreSQL may carry several statements, so a
//! condition must not be able to end the statement or the parentheses and start another.

use anyhow::{Result, bail};

/// Accepts a single boolean expression and rejects anything that could leave it.
///
/// Rejected: `;`, comments (`--`, `/*`), unbalanced or early-closing parentheses, an unterminated quote,
/// and `\` and `$` (escape strings and dollar quoting hide quotes from this scan). The message says what to do instead.
pub fn validate_filter(text: &str) -> Result<()> {
    let mut chars = text.chars().peekable();
    let (mut single, mut double) = (false, false);
    let mut depth = 0usize;
    while let Some(c) = chars.next() {
        match c {
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            _ if single || double => {}
            ';' => bail!(
                "a filter is one condition; remove the ';' (use the SQL editor for several statements)"
            ),
            '-' if chars.peek() == Some(&'-') => bail!("a filter cannot contain a comment ('--')"),
            '/' if chars.peek() == Some(&'*') => bail!("a filter cannot contain a comment ('/*')"),
            '\\' | '$' => bail!(
                "a filter cannot contain '{c}'; use the SQL editor for escape strings and dollar quoting"
            ),
            '(' => depth += 1,
            ')' => match depth.checked_sub(1) {
                Some(d) => depth = d,
                None => bail!("unbalanced ')' in the filter"),
            },
            _ => {}
        }
    }
    if single || double {
        bail!("unterminated quote in the filter");
    }
    if depth != 0 {
        bail!("unbalanced '(' in the filter");
    }
    if text.trim().is_empty() {
        bail!("the filter is empty");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate_filter;

    #[test]
    fn plain_conditions_pass() {
        for ok in [
            "age > 30",
            "city = 'Jakarta' AND age >= 18",
            "(a = 1 OR b = 2) AND c IS NOT NULL",
            "name LIKE '%o''neil%'",
            "\"weird col\" = 'x;y'", // a ';' inside a string is data
            "note = 'a -- b'",       // so is a comment marker
            "tags[1] = 'x'",
            "created > '2024-01-01'::timestamp",
        ] {
            assert!(validate_filter(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn anything_that_could_start_another_statement_is_rejected() {
        for bad in [
            "1=1; DROP TABLE t",
            "1=1) OR (1=1", // closes the wrapper parenthesis
            "a = 1 -- and more",
            "a = 1 /* x */",
            "a = 'unterminated",
            "a = \"unterminated",
            "(a = 1",
            "a = 1)",
            "a = E'\\'; DROP TABLE t; --'",
            "a = $$ ' $$ ; DROP TABLE t; $$ ' $$",
            "   ",
            "",
        ] {
            assert!(validate_filter(bad).is_err(), "{bad}");
        }
    }
}
