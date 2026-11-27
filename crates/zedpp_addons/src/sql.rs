//! SQL text helpers shared by the database panel: splitting a script into statements (aware of
//! strings, quoted names, comments, Postgres dollar quotes and trigger bodies), and quoting.

use std::ops::Range;

/// Byte ranges of the statements in `text`. Each range includes its terminating `;` (the last
/// statement may have none). `;` inside strings, quoted identifiers, comments, `$tag$` bodies and
/// `CREATE TRIGGER ... BEGIN ... END` bodies does not split.
pub fn statement_ranges(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut ix = 0;
    // Trigger bodies: inside CREATE TRIGGER, `;` only ends the statement once BEGIN/CASE ... END
    // blocks are closed.
    let mut words: Vec<String> = Vec::new();
    let mut block_depth: i32 = 0;
    while ix < bytes.len() {
        let byte = bytes[ix];
        match byte {
            b'\'' | b'"' | b'`' => {
                ix = skip_quoted(bytes, ix, byte);
                continue;
            }
            b'[' => {
                ix = bytes[ix..].iter().position(|&b| b == b']').map_or(bytes.len(), |end| ix + end + 1);
                continue;
            }
            b'-' if bytes.get(ix + 1) == Some(&b'-') => {
                ix = bytes[ix..].iter().position(|&b| b == b'\n').map_or(bytes.len(), |end| ix + end + 1);
                continue;
            }
            b'#' if words.is_empty() && is_line_start(bytes, ix) => {
                // MySQL-style comment line
                ix = bytes[ix..].iter().position(|&b| b == b'\n').map_or(bytes.len(), |end| ix + end + 1);
                continue;
            }
            b'/' if bytes.get(ix + 1) == Some(&b'*') => {
                ix = text[ix + 2..].find("*/").map_or(bytes.len(), |end| ix + 2 + end + 2);
                continue;
            }
            b'$' => {
                if let Some(tag_end) = dollar_tag_end(bytes, ix) {
                    let tag = &text[ix..tag_end];
                    ix = text[tag_end..].find(tag).map_or(bytes.len(), |end| tag_end + end + tag.len());
                    continue;
                }
            }
            b';' => {
                let in_trigger = words.len() >= 2
                    && words[0] == "CREATE"
                    && words.iter().take(4).any(|word| word == "TRIGGER");
                if !in_trigger || (block_depth == 0 && words.iter().any(|word| word == "END")) {
                    ranges.push(start..ix + 1);
                    start = ix + 1;
                    words.clear();
                    block_depth = 0;
                }
                ix += 1;
                continue;
            }
            _ if byte.is_ascii_alphabetic() || byte == b'_' => {
                let end = bytes[ix..]
                    .iter()
                    .position(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
                    .map_or(bytes.len(), |len| ix + len);
                let word = text[ix..end].to_ascii_uppercase();
                match word.as_str() {
                    "BEGIN" | "CASE" => block_depth += 1,
                    "END" => block_depth -= 1,
                    _ => {}
                }
                words.push(word);
                ix = end;
                continue;
            }
            _ => {}
        }
        ix += 1;
    }
    ranges.push(start..text.len());
    ranges
}

fn is_line_start(bytes: &[u8], ix: usize) -> bool {
    bytes[..ix].iter().rev().take_while(|&&b| b != b'\n').all(|b| b.is_ascii_whitespace())
}

/// Index just past a closing quote; doubled quotes (`''`) stay inside.
// shortcut: standard SQL quoting only; MySQL backslash escapes like 'it\'s' split wrongly, select the text to run those
fn skip_quoted(bytes: &[u8], open: usize, quote: u8) -> usize {
    let mut ix = open + 1;
    while ix < bytes.len() {
        if bytes[ix] == quote {
            if bytes.get(ix + 1) == Some(&quote) {
                ix += 2;
                continue;
            }
            return ix + 1;
        }
        ix += 1;
    }
    bytes.len()
}

/// For `$tag$` or `$$` at `ix`, the index just past the opening tag.
fn dollar_tag_end(bytes: &[u8], ix: usize) -> Option<usize> {
    let rest = &bytes[ix + 1..];
    let len = rest.iter().position(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))?;
    (rest[len] == b'$' && !rest[..len].first().is_some_and(u8::is_ascii_digit)).then_some(ix + 1 + len + 1)
}

/// Only whitespace, `;` and comments.
pub fn is_blank(sql: &str) -> bool {
    let mut rest = sql.trim();
    loop {
        if rest.is_empty() || rest.chars().all(|ch| ch == ';' || ch.is_whitespace()) {
            return true;
        }
        if let Some(after) = rest.strip_prefix("--") {
            rest = after.split_once('\n').map_or("", |(_, tail)| tail).trim();
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after.split_once("*/").map_or("", |(_, tail)| tail).trim();
        } else {
            return false;
        }
    }
}

/// Non-blank statements of a script.
pub fn statements(text: &str) -> Vec<&str> {
    statement_ranges(text)
        .into_iter()
        .map(|range| text[range].trim())
        .filter(|statement| !is_blank(statement))
        .collect()
}

/// The statement containing `offset`; on a blank stretch, the statement before it.
pub fn statement_at(text: &str, offset: usize) -> String {
    let segments = statement_ranges(text);
    let current = segments
        .iter()
        .position(|range| offset <= range.end)
        .unwrap_or(segments.len() - 1);
    segments[..=current]
        .iter()
        .rev()
        .find(|range| !is_blank(&text[(*range).clone()]))
        .map(|range| text[range.clone()].trim().to_string())
        .unwrap_or_default()
}

/// A `-- db: name-or-path` line in a .sql file picks the database or connection.
pub fn db_hint(text: &str) -> Option<String> {
    text.lines()
        .find_map(|line| line.trim().strip_prefix("-- db:"))
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_only_on_real_statement_ends() {
        let script = "INSERT INTO t VALUES ('a;b', \"c;d\", `e;f`, [g;h]); -- x; y\n\
            /* z; */ SELECT 'it''s; fine';\n\
            CREATE TRIGGER tr AFTER INSERT ON t BEGIN UPDATE t SET a = CASE WHEN 1 THEN 'x' END; DELETE FROM u; END;\n\
            CREATE FUNCTION f() RETURNS int AS $body$ SELECT 1; $body$ LANGUAGE sql;\n\
            SELECT $$a;b$$;\n\
            SELECT 'C:\\';\n\
            SELECT 1";
        let found = statements(script);
        assert_eq!(found.len(), 7, "{found:#?}");
        assert!(found[2].starts_with("CREATE TRIGGER") && found[2].ends_with("END;"));
        assert!(found[3].ends_with("LANGUAGE sql;"));
        assert_eq!(found[6], "SELECT 1");
    }

    #[test]
    fn picks_statement_under_cursor() {
        let text = "-- db: dev.db\nSELECT 1;\n\nSELECT 2\n  FROM t;\n-- trailing\n";
        assert_eq!(statement_at(text, 15), "-- db: dev.db\nSELECT 1;");
        assert_eq!(statement_at(text, text.find("FROM").unwrap()), "SELECT 2\n  FROM t;");
        assert_eq!(statement_at(text, text.len()), "SELECT 2\n  FROM t;");
        assert_eq!(statement_at("", 0), "");
        assert_eq!(db_hint(text).as_deref(), Some("dev.db"));
        assert_eq!(db_hint("SELECT 1;"), None);
        assert!(is_blank(" -- a\n/* b */ ;\n"));
        assert!(!is_blank("-- a\nSELECT 1"));
    }
}
