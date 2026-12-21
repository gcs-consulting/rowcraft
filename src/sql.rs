//! SQL text helpers: statement splitting, "statement at caret", and syntax colours.

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId};

/// Byte ranges of each statement in `text` (trimmed, without the trailing `;`).
pub fn split_statements(text: &str) -> Vec<std::ops::Range<usize>> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'\'' | b'"' | b'`' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == c {
                        if i + 1 < bytes.len() && bytes[i + 1] == c {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
            }
            b'$' => {
                if let Some(end) = dollar_quote_end(text, i) {
                    i = end - 1;
                }
            }
            b'[' => {
                while i < bytes.len() && bytes[i] != b']' {
                    i += 1;
                }
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b';' => {
                push_trimmed(text, start, i, &mut out);
                start = i + 1;
            }
            // SQL Server scripts separate batches with a line holding only GO.
            b'\n' => {
                let line_start = i + 1;
                let line_end = text[line_start..].find('\n').map(|p| line_start + p).unwrap_or(text.len());
                if text[line_start..line_end].trim().eq_ignore_ascii_case("go") {
                    push_trimmed(text, start, i, &mut out);
                    start = line_end;
                    // Continue at the GO line's newline so a following GO line is seen too.
                    i = line_end.max(i + 1) - 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    push_trimmed(text, start, text.len(), &mut out);
    out
}

fn push_trimmed(text: &str, start: usize, end: usize, out: &mut Vec<std::ops::Range<usize>>) {
    let end = end.min(text.len());
    if start >= end {
        return;
    }
    let slice = &text[start..end];
    // Skip statements that are only whitespace or comments.
    if strip_comments(slice).trim().is_empty() {
        return;
    }
    // Drop leading whitespace and comments so the range starts at real SQL.
    let mut lead = 0usize;
    loop {
        let rest = &slice[lead..];
        let ws = rest.len() - rest.trim_start().len();
        lead += ws;
        let rest = &slice[lead..];
        if rest.starts_with("--") {
            lead += rest.find('\n').map(|p| p + 1).unwrap_or(rest.len());
        } else if rest.starts_with("/*") {
            lead += rest.find("*/").map(|p| p + 2).unwrap_or(rest.len());
        } else {
            break;
        }
    }
    let trail = slice.len() - slice.trim_end().len();
    if start + lead >= end - trail {
        return;
    }
    out.push(start + lead..end - trail);
}

fn strip_comments(s: &str) -> String {
    let mut out = String::new();
    for line in s.lines() {
        let l = match line.find("--") {
            Some(p) => &line[..p],
            None => line,
        };
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// The statement the caret is in. If the caret sits after a statement's `;`
/// (on the same line or in blank space after it), that statement is used.
pub fn statement_at(text: &str, caret: usize) -> Option<std::ops::Range<usize>> {
    let stmts = split_statements(text);
    if stmts.is_empty() {
        return None;
    }
    if let Some(r) = stmts.iter().find(|r| caret >= r.start && caret <= r.end) {
        return Some(r.clone());
    }
    // Nearest statement before the caret, else the first after it.
    stmts
        .iter()
        .rev()
        .find(|r| r.end <= caret)
        .or_else(|| stmts.iter().find(|r| r.start >= caret))
        .cloned()
}

pub const KEYWORDS: &[&str] = &[
    "select", "from", "where", "and", "or", "not", "insert", "into", "values", "update", "set",
    "delete", "create", "table", "view", "index", "unique", "primary", "key", "foreign",
    "references", "drop", "alter", "add", "column", "rename", "to", "as", "on", "join", "left",
    "right", "inner", "outer", "cross", "full", "group", "by", "order", "having", "limit",
    "offset", "distinct", "union", "all", "except", "intersect", "case", "when", "then", "else",
    "end", "null", "is", "in", "between", "like", "glob", "exists", "default", "check",
    "constraint", "if", "begin", "commit", "rollback", "transaction", "trigger", "with",
    "recursive", "asc", "desc", "pragma", "explain", "query", "plan", "integer", "text", "real",
    "blob", "numeric", "autoincrement", "without", "rowid", "replace", "conflict", "abort",
    "ignore", "fail", "temp", "temporary", "vacuum", "analyze", "attach", "detach", "database",
    "collate", "nocase", "cast", "using", "natural", "returning", "true", "false", "varchar",
    "int", "boolean", "date", "datetime", "for", "each", "row", "after", "before", "instead", "of",
    "function", "returns", "language", "schema", "serial", "bigserial", "bigint", "smallint",
    "timestamp", "timestamptz", "jsonb", "json", "uuid", "ilike", "similar", "lateral",
    "materialized", "do", "declare", "return", "only", "nulls", "first", "last", "grant",
    "revoke", "truncate", "show", "copy", "sequence", "extension", "type", "enum", "start",
    "fetch", "next", "rows", "window", "over", "partition", "filter", "array", "numeric", "decimal",
    "go", "tran", "exec", "execute", "top", "nvarchar", "nchar", "identity", "procedure", "proc",
    "print", "output", "merge", "matched", "use", "bit", "datetime2", "uniqueidentifier", "nolock",
];

/// The first keyword of a statement, upper-cased, skipping comments and `(`.
pub fn first_keyword(sql: &str) -> String {
    let mut rest = sql.trim_start();
    loop {
        if rest.starts_with("--") {
            rest = rest.find('\n').map(|p| &rest[p + 1..]).unwrap_or("").trim_start();
        } else if rest.starts_with("/*") {
            rest = rest.find("*/").map(|p| &rest[p + 2..]).unwrap_or("").trim_start();
        } else if let Some(r) = rest.strip_prefix('(') {
            rest = r.trim_start();
        } else {
            break;
        }
    }
    rest.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').next().unwrap_or("").to_ascii_uppercase()
}

/// If a PostgreSQL dollar quote (`$$` or `$tag$`) opens at byte `i`, the
/// byte index just after its closing tag (or the end of the text).
pub fn dollar_quote_end(text: &str, i: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut j = i + 1;
    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
        j += 1;
    }
    if j >= bytes.len() || bytes[j] != b'$' || bytes.get(i + 1).map_or(false, |b| b.is_ascii_digit()) {
        return None;
    }
    let tag = &text[i..=j];
    Some(text[j + 1..].find(tag).map(|p| j + 1 + p + tag.len()).unwrap_or(text.len()))
}

pub fn is_keyword(word: &str) -> bool {
    KEYWORDS.contains(&word.to_ascii_lowercase().as_str())
}

pub struct Palette {
    pub text: Color32,
    pub keyword: Color32,
    pub string: Color32,
    pub number: Color32,
    pub comment: Color32,
    pub ident: Color32,
}

pub const PALETTE: Palette = Palette {
    text: Color32::from_rgb(0xBC, 0xBE, 0xC4),
    keyword: Color32::from_rgb(0xCF, 0x8E, 0x6D),
    string: Color32::from_rgb(0x6A, 0xAB, 0x73),
    number: Color32::from_rgb(0x2A, 0xAC, 0xB8),
    comment: Color32::from_rgb(0x7A, 0x7E, 0x85),
    ident: Color32::from_rgb(0xC7, 0x7D, 0xBB),
};

/// Colour SQL text into a layout job. `current` (a byte range) is the statement
/// that ⌘⏎ would run; it gets a faint background like the original's highlight.
pub fn highlight(text: &str, font: FontId, current: Option<std::ops::Range<usize>>) -> LayoutJob {
    let mut job = LayoutJob::default();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let cur_bg = Color32::from_rgb(0x26, 0x28, 0x2E);
    let push = |job: &mut LayoutJob, s: usize, e: usize, color: Color32| {
        // Split on the current-statement boundaries so the background is exact.
        let mut cuts = vec![s, e];
        if let Some(r) = &current {
            if r.start > s && r.start < e {
                cuts.push(r.start);
            }
            if r.end > s && r.end < e {
                cuts.push(r.end);
            }
        }
        cuts.sort_unstable();
        for w in cuts.windows(2) {
            if w[0] == w[1] {
                continue;
            }
            let inside = current.as_ref().map_or(false, |r| w[0] >= r.start && w[1] <= r.end);
            let fmt = TextFormat {
                font_id: font.clone(),
                color,
                background: if inside { cur_bg } else { Color32::TRANSPARENT },
                ..Default::default()
            };
            job.append(&text[w[0]..w[1]], 0.0, fmt);
        }
    };
    while i < bytes.len() {
        let c = bytes[i];
        let start = i;
        if c == b'-' && bytes.get(i + 1) == Some(&b'-') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            push(&mut job, start, i, PALETTE.comment);
        } else if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            push(&mut job, start, i, PALETTE.comment);
        } else if let Some(end) = (c == b'$').then(|| dollar_quote_end(text, i)).flatten() {
            i = end;
            push(&mut job, start, i, PALETTE.string);
        } else if c == b'\'' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'\'' {
                i += 1;
            }
            i = (i + 1).min(bytes.len());
            push(&mut job, start, i, PALETTE.string);
        } else if c == b'"' || c == b'`' {
            i += 1;
            while i < bytes.len() && bytes[i] != c {
                i += 1;
            }
            i = (i + 1).min(bytes.len());
            push(&mut job, start, i, PALETTE.ident);
        } else if c.is_ascii_digit() {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.') {
                i += 1;
            }
            push(&mut job, start, i, PALETTE.number);
        } else if c.is_ascii_alphabetic() || c == b'_' {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let color = if is_keyword(&text[start..i]) { PALETTE.keyword } else { PALETTE.text };
            push(&mut job, start, i, color);
        } else {
            // Advance one full UTF-8 character.
            let ch_len = text[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            i += ch_len;
            push(&mut job, start, i, PALETTE.text);
        }
    }
    job
}

/// Quote an identifier for SQLite.
pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Quote a text literal.
pub fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_and_finds() {
        let t = "select 1;\n-- c; x\nselect ';' ;\n\n";
        let s = split_statements(t);
        assert_eq!(s.len(), 2);
        assert_eq!(&t[s[0].clone()], "select 1");
        assert_eq!(&t[s[1].clone()], "select ';'");
        assert_eq!(&t[statement_at(t, t.len()).unwrap()], "select ';'");
        assert_eq!(&t[statement_at(t, 3).unwrap()], "select 1");
        let f = "create function f() returns int as $body$ begin return 1; end; $body$ language plpgsql;\nselect $1, f();";
        let s = split_statements(f);
        assert_eq!(s.len(), 2);
        assert!(f[s[0].clone()].ends_with("language plpgsql"));
        assert_eq!(first_keyword("-- c\n (select 1)"), "SELECT");
        let g = "create table t (a int)\nGO\nGO\ninsert into t values (1)\ngo\nselect * from t";
        let s: Vec<&str> = split_statements(g).into_iter().map(|r| &g[r]).collect();
        assert_eq!(s, vec!["create table t (a int)", "insert into t values (1)", "select * from t"]);
    }
}
