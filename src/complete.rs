//! Code completion for the query console: schema (or ClickHouse database),
//! table/view and column names from the data source, aliases from the
//! statement, and SQL keywords.
//!
//! The statement around the caret is read with a small tokenizer to find
//! what is being typed (`ord|`, `o.|`, `public.|`, `"Mixed|`) and which
//! tables the statement uses (`FROM orders o JOIN customers AS c …`), so
//! `o.` lists the columns of `orders` and `WHERE |` the columns of every
//! table in the statement.

use crate::db::{SchemaInfo, TableInfo};
use crate::sql;
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Flavor {
    Sqlite,
    Postgres,
    Mssql,
    ClickHouse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ItemKind {
    Column,
    Alias,
    Table,
    View,
    Schema,
    Keyword,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub label: String,
    /// Shown dimmed on the right: column type and table, or a table's schema.
    pub detail: String,
    /// Text that replaces the typed word.
    pub insert: String,
    pub kind: ItemKind,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Completion {
    /// Byte range of the text being replaced (the typed word, with an opening quote).
    pub start: usize,
    pub end: usize,
    /// What has been typed so far (without quotes).
    pub prefix: String,
    pub items: Vec<Item>,
}

pub struct Catalog<'a> {
    pub schemas: &'a [SchemaInfo],
    pub default_schema: Option<String>,
    pub flavor: Flavor,
}

const MAX_ITEMS: usize = 60;

// ───────────────────────────── tokens ─────────────────────────────

#[derive(Clone, Debug, PartialEq)]
enum TokKind {
    /// Name or keyword; `quote` is the opening quote character, if any.
    Ident { name: String, quote: Option<char>, closed: bool },
    Punct(char),
    /// String literal, comment or number; `closed` is false if unterminated.
    Other { closed: bool },
}

#[derive(Clone, Debug)]
struct Tok {
    kind: TokKind,
    start: usize,
    end: usize,
}

impl Tok {
    fn ident(&self) -> Option<&str> {
        match &self.kind {
            TokKind::Ident { name, .. } => Some(name),
            _ => None,
        }
    }
    /// An unquoted word, upper-cased (for keyword checks).
    fn word(&self) -> Option<String> {
        match &self.kind {
            TokKind::Ident { name, quote: None, .. } => Some(name.to_ascii_uppercase()),
            _ => None,
        }
    }
    fn is_punct(&self, c: char) -> bool {
        self.kind == TokKind::Punct(c)
    }
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn tokenize(text: &str, flavor: Flavor) -> Vec<Tok> {
    let mut out = Vec::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let at = |i: usize| chars.get(i).map(|&(_, c)| c);
    let pos = |i: usize| chars.get(i).map(|&(b, _)| b).unwrap_or(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i].1;
        let start = pos(i);
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '-' && at(i + 1) == Some('-') {
            while i < chars.len() && chars[i].1 != '\n' {
                i += 1;
            }
            // A line comment ends at the newline; the caret right before it is inside.
            out.push(Tok { kind: TokKind::Other { closed: i < chars.len() }, start, end: pos(i) });
            continue;
        }
        if c == '/' && at(i + 1) == Some('*') {
            i += 2;
            let mut closed = false;
            while i < chars.len() {
                if chars[i].1 == '*' && at(i + 1) == Some('/') {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            out.push(Tok { kind: TokKind::Other { closed }, start, end: pos(i) });
            continue;
        }
        if c == '\'' {
            i += 1;
            let mut closed = false;
            while i < chars.len() {
                if chars[i].1 == '\'' {
                    if at(i + 1) == Some('\'') {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            out.push(Tok { kind: TokKind::Other { closed }, start, end: pos(i) });
            continue;
        }
        if flavor == Flavor::Postgres && c == '$' {
            if let Some(end) = sql::dollar_quote_end(text, start) {
                let closed = end < text.len() || text[start..].matches('$').count() >= 4;
                while i < chars.len() && pos(i) < end {
                    i += 1;
                }
                out.push(Tok { kind: TokKind::Other { closed }, start, end });
                continue;
            }
        }
        let close = match c {
            '"' => Some('"'),
            '`' if matches!(flavor, Flavor::ClickHouse | Flavor::Sqlite) => Some('`'),
            '[' if matches!(flavor, Flavor::Mssql | Flavor::Sqlite) => Some(']'),
            _ => None,
        };
        if let Some(close) = close {
            i += 1;
            let mut name = String::new();
            let mut closed = false;
            while i < chars.len() {
                let ch = chars[i].1;
                if ch == close {
                    if close != ']' && at(i + 1) == Some(close) {
                        name.push(close);
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                if ch == '\n' {
                    break;
                }
                name.push(ch);
                i += 1;
            }
            out.push(Tok { kind: TokKind::Ident { name, quote: Some(c), closed }, start, end: pos(i) });
            continue;
        }
        if c.is_ascii_digit() {
            while i < chars.len() && (chars[i].1.is_ascii_alphanumeric() || chars[i].1 == '.' || chars[i].1 == '_') {
                i += 1;
            }
            out.push(Tok { kind: TokKind::Other { closed: true }, start, end: pos(i) });
            continue;
        }
        if is_ident_char(c) {
            while i < chars.len() && is_ident_char(chars[i].1) {
                i += 1;
            }
            let name = text[start..pos(i)].to_string();
            out.push(Tok { kind: TokKind::Ident { name, quote: None, closed: true }, start, end: pos(i) });
            continue;
        }
        out.push(Tok { kind: TokKind::Punct(c), start, end: pos(i + 1) });
        i += 1;
    }
    out
}

// ───────────────────────────── statement reading ─────────────────────────────

/// A table used by the statement, with its alias.
#[derive(Clone, Debug, PartialEq)]
struct TableRef {
    schema: Option<String>,
    name: String,
    alias: Option<String>,
}

/// Words after which a table name is expected.
const TABLE_KEYWORDS: &[&str] = &["FROM", "JOIN", "UPDATE", "INTO", "TABLE", "USING"];
/// Words that end a list of tables / start a new clause.
const CLAUSE_KEYWORDS: &[&str] = &[
    "SELECT", "FROM", "WHERE", "JOIN", "ON", "GROUP", "ORDER", "HAVING", "LIMIT", "OFFSET", "UNION", "EXCEPT", "INTERSECT", "SET",
    "VALUES", "INTO", "UPDATE", "DELETE", "INSERT", "RETURNING", "WINDOW", "QUALIFY", "FETCH", "TOP", "BY", "AND", "OR", "NOT",
    "CASE", "WHEN", "THEN", "ELSE", "END", "IN", "IS", "LIKE", "ILIKE", "BETWEEN", "AS", "DISTINCT", "WITH", "USING", "TABLE",
    "OVER", "PARTITION", "PREWHERE", "FINAL", "SAMPLE", "ARRAY", "OUTPUT", "MERGE", "MATCHED", "CROSS", "NATURAL",
];
/// Words that may stand between `FROM a` and the next table (`LEFT OUTER JOIN`, …).
const JOIN_WORDS: &[&str] = &["LEFT", "RIGHT", "INNER", "OUTER", "FULL", "CROSS", "NATURAL", "LATERAL", "ANY", "ALL", "SEMI", "ANTI", "ASOF", "GLOBAL", "STRAIGHT_JOIN"];

fn is_reserved(word: &str) -> bool {
    let up = word.to_ascii_uppercase();
    CLAUSE_KEYWORDS.contains(&up.as_str()) || JOIN_WORDS.contains(&up.as_str()) || matches!(up.as_str(), "LIMIT" | "WHERE" | "ORDER" | "GROUP" | "WITH" | "FOR")
}

/// Tables named after FROM / JOIN / UPDATE / INTO, with their aliases.
fn table_refs(toks: &[Tok]) -> Vec<TableRef> {
    let mut refs = Vec::new();
    let mut i = 0;
    let mut in_from = false;
    while i < toks.len() {
        let w = toks[i].word();
        let starts = match w.as_deref() {
            Some(k) if TABLE_KEYWORDS.contains(&k) => {
                in_from = k == "FROM";
                true
            }
            _ if in_from && toks[i].is_punct(',') => true,
            Some(k) if CLAUSE_KEYWORDS.contains(&k) && k != "AS" => {
                in_from = false;
                false
            }
            _ => false,
        };
        i += 1;
        if !starts {
            continue;
        }
        // `name`, `schema.name` or `db.schema.name`.
        let mut parts: Vec<String> = Vec::new();
        while i < toks.len() {
            let Some(name) = toks[i].ident() else { break };
            if toks[i].word().map_or(false, |w| is_reserved(&w)) && parts.is_empty() {
                break;
            }
            parts.push(name.to_string());
            i += 1;
            if i < toks.len() && toks[i].is_punct('.') {
                i += 1;
            } else {
                break;
            }
        }
        if parts.is_empty() {
            continue;
        }
        let name = parts.pop().unwrap_or_default();
        let schema = parts.pop();
        // Optional `AS alias` / `alias`.
        let mut alias = None;
        if i < toks.len() && toks[i].word().as_deref() == Some("AS") {
            i += 1;
        }
        if let Some(t) = toks.get(i) {
            if let Some(a) = t.ident() {
                let reserved = t.word().map_or(false, |w| is_reserved(&w) || sql::is_keyword(&w));
                if !reserved && !toks.get(i + 1).map_or(false, |n| n.is_punct('.') || n.is_punct('(')) {
                    alias = Some(a.to_string());
                    i += 1;
                }
            }
        }
        refs.push(TableRef { schema, name, alias });
    }
    refs
}

/// What kind of name fits at the caret.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Want {
    Tables,
    Columns,
    Anything,
}

fn want_at(before: &[Tok]) -> Want {
    let Some(last) = before.last() else { return Want::Anything };
    if let Some(w) = last.word() {
        if TABLE_KEYWORDS.contains(&w.as_str()) {
            return Want::Tables;
        }
    }
    // Most recent clause keyword decides.
    let mut depth = 0i32;
    let mut saw_paren_after_into = false;
    for t in before.iter().rev() {
        if t.is_punct(')') {
            depth += 1;
            continue;
        }
        if t.is_punct('(') {
            if depth == 0 {
                saw_paren_after_into = true;
            }
            depth -= 1;
            continue;
        }
        let Some(w) = t.word() else { continue };
        match w.as_str() {
            "FROM" | "JOIN" if last.is_punct(',') && w == "FROM" => return Want::Tables,
            "FROM" | "JOIN" | "UPDATE" | "TABLE" => {
                return if last.ident().is_some() { Want::Anything } else { Want::Tables };
            }
            "INTO" => return if saw_paren_after_into { Want::Columns } else { Want::Tables },
            "SELECT" | "WHERE" | "ON" | "AND" | "OR" | "BY" | "SET" | "HAVING" | "WHEN" | "THEN" | "ELSE" | "CASE" | "NOT" | "IN"
            | "BETWEEN" | "LIKE" | "ILIKE" | "IS" | "DISTINCT" | "RETURNING" | "PREWHERE" | "USING" | "OUTPUT" | "TOP" => return Want::Columns,
            _ => {}
        }
    }
    Want::Anything
}

// ───────────────────────────── matching ─────────────────────────────

/// 0 = starts with the prefix, 1 = a word inside starts with it (`cust_id` ~ `id`),
/// 2 = contains it; None = no match.
fn match_rank(name: &str, prefix: &str) -> Option<u8> {
    if prefix.is_empty() {
        return Some(0);
    }
    let n = name.to_lowercase();
    let p = prefix.to_lowercase();
    if n.starts_with(&p) {
        Some(0)
    } else if n.split(|c: char| c == '_' || c == '$').skip(1).any(|part| part.starts_with(&p)) {
        Some(1)
    } else if p.chars().count() >= 2 && n.contains(&p) {
        Some(2)
    } else {
        None
    }
}

/// The name as it must be written in SQL (quoted when needed).
fn sql_name(name: &str, flavor: Flavor, quote: Option<char>) -> String {
    let plain = name.chars().next().map_or(false, |c| c.is_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
        && !is_reserved(name);
    // PostgreSQL folds unquoted names to lower case.
    let plain = plain && (flavor != Flavor::Postgres || !name.chars().any(|c| c.is_uppercase()));
    match quote {
        Some('[') => format!("[{}]", name.replace(']', "]]")),
        Some('`') => format!("`{}`", name.replace('`', "``")),
        Some(_) => format!("\"{}\"", name.replace('"', "\"\"")),
        None if plain => name.to_string(),
        None if flavor == Flavor::Mssql => format!("[{}]", name.replace(']', "]]")),
        None if flavor == Flavor::ClickHouse => format!("`{}`", name.replace('`', "``")),
        None => format!("\"{}\"", name.replace('"', "\"\"")),
    }
}

fn eq_name(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

impl Catalog<'_> {
    fn all_tables(&self) -> impl Iterator<Item = &TableInfo> {
        self.schemas.iter().flat_map(|s| s.tables.iter().chain(s.views.iter()))
    }

    fn schema(&self, name: &str) -> Option<&SchemaInfo> {
        self.schemas.iter().find(|s| s.name == name).or_else(|| self.schemas.iter().find(|s| eq_name(&s.name, name)))
    }

    /// Find a table by `[schema.]name`, preferring the default schema.
    fn find(&self, schema: Option<&str>, name: &str) -> Option<&TableInfo> {
        fn table_in<'s>(s: &'s SchemaInfo, name: &str) -> Option<&'s TableInfo> {
            let list = || s.tables.iter().chain(s.views.iter());
            list().find(|t| t.name == name).or_else(|| list().find(|t| eq_name(&t.name, name)))
        }
        let in_schema = |s| table_in(s, name);
        if let Some(sn) = schema {
            return self.schema(sn).and_then(in_schema);
        }
        if let Some(d) = self.default_schema.as_deref().and_then(|d| self.schema(d)) {
            if let Some(t) = in_schema(d) {
                return Some(t);
            }
        }
        self.schemas.iter().find_map(in_schema)
    }

    fn schema_word(&self) -> &'static str {
        if self.flavor == Flavor::ClickHouse { "database" } else { "schema" }
    }
}

struct Collector<'p> {
    prefix: &'p str,
    quote: Option<char>,
    flavor: Flavor,
    seen: HashSet<(String, String)>,
    items: Vec<(u8, u8, Item)>,
}

impl Collector<'_> {
    /// `group` orders kinds for the context (lower first).
    fn add(&mut self, group: u8, kind: ItemKind, name: &str, detail: String) {
        let Some(rank) = match_rank(name, self.prefix) else { return };
        if !self.seen.insert((name.to_string(), detail.clone())) {
            return;
        }
        let insert = if kind == ItemKind::Keyword {
            // Follow the case the keyword was started in.
            if self.prefix.chars().next().map_or(false, |c| c.is_lowercase()) { name.to_lowercase() } else { name.to_uppercase() }
        } else {
            sql_name(name, self.flavor, self.quote)
        };
        let label = if kind == ItemKind::Keyword { insert.clone() } else { name.to_string() };
        self.items.push((rank, group, Item { label, detail, insert, kind }));
    }

    fn table(&mut self, group: u8, t: &TableInfo, show_schema: bool) {
        let detail = if show_schema { t.schema.clone() } else { String::new() };
        self.add(group, if t.is_view { ItemKind::View } else { ItemKind::Table }, &t.name, detail);
    }

    fn columns(&mut self, group: u8, t: &TableInfo, show_table: bool) {
        for c in &t.columns {
            let ty = c.decl_type.to_lowercase();
            let detail = if show_table { format!("{ty} · {}", t.name) } else { ty };
            self.add(group, ItemKind::Column, &c.name, detail);
        }
    }

    fn finish(mut self) -> Vec<Item> {
        // Exact-start matches first, then by context group, then shorter names.
        self.items.sort_by(|a, b| {
            (a.0, a.1, a.2.label.len(), a.2.label.to_lowercase()).cmp(&(b.0, b.1, b.2.label.len(), b.2.label.to_lowercase()))
        });
        self.items.into_iter().take(MAX_ITEMS).map(|(_, _, i)| i).collect()
    }
}

/// Suggestions for the caret at byte `caret` in `text`. `explicit` (Ctrl+Space)
/// lists names even before anything is typed.
pub fn complete(text: &str, caret: usize, cat: &Catalog, explicit: bool) -> Option<Completion> {
    let caret = caret.min(text.len());
    if !text.is_char_boundary(caret) {
        return None;
    }
    // The statement around the caret (the text after the previous `;`).
    // (Statements are trimmed, so the caret may sit in spaces just after one.)
    let stmt = sql::split_statements(text)
        .into_iter()
        .filter(|r| r.start <= caret)
        .last()
        .filter(|r| caret <= r.end || !text[r.end..caret].contains(';'))
        .unwrap_or(caret..caret);
    let stmt_start = stmt.start.min(caret);
    let all = tokenize(&text[stmt_start..stmt.end.max(caret)], cat.flavor);
    let rel = caret - stmt_start;
    let before: Vec<Tok> = all.iter().filter(|t| t.start < rel).cloned().collect();

    // What is being typed: a word (maybe quoted) ending at the caret.
    let (start, prefix, quote, done_before) = match before.last() {
        Some(t) if t.end >= rel => match &t.kind {
            // Inside (or right after) a string, comment or number: nothing to complete.
            TokKind::Other { .. } => return None,
            TokKind::Ident { quote, closed, .. } => {
                if quote.is_some() && *closed && t.end == rel {
                    return None; // caret right after a closing quote
                }
                let typed = &text[stmt_start + t.start..caret];
                let name = if quote.is_some() { typed[1..].to_string() } else { typed.to_string() };
                (stmt_start + t.start, name, *quote, before.len() - 1)
            }
            TokKind::Punct(_) => (caret, String::new(), None, before.len()),
        },
        _ => (caret, String::new(), None, before.len()),
    };
    if prefix.is_empty() && !explicit && !before.last().map_or(false, |t| t.is_punct('.') && t.end == rel) {
        return None;
    }
    let ctx = &before[..done_before];

    // `a.` / `a.b.` before the word.
    let mut qual: Vec<String> = Vec::new();
    let mut k = ctx.len();
    let mut next_start = start - stmt_start; // where the typed word begins
    while k >= 2 && qual.len() < 2 {
        let (dot, name_tok) = (&ctx[k - 1], &ctx[k - 2]);
        let Some(name) = name_tok.ident() else { break };
        if !dot.is_punct('.') || dot.end != next_start || name_tok.end != dot.start {
            break;
        }
        qual.insert(0, name.to_string());
        next_start = name_tok.start;
        k -= 2;
    }
    let refs = table_refs(&all);
    let mut col = Collector { prefix: &prefix, quote, flavor: cat.flavor, seen: HashSet::new(), items: Vec::new() };

    if !qual.is_empty() {
        let q = qual.last().cloned().unwrap_or_default();
        if qual.len() == 2 {
            if let Some(t) = cat.find(Some(&qual[0]), &q) {
                col.columns(0, t, false);
            }
        } else {
            // Alias or table of this statement, then any table, then a schema.
            let by_ref = refs.iter().find(|r| r.alias.as_deref().map_or(false, |a| eq_name(a, &q))).or_else(|| refs.iter().find(|r| r.alias.is_none() && eq_name(&r.name, &q)));
            let table = match by_ref {
                Some(r) => cat.find(r.schema.as_deref(), &r.name),
                None => cat.find(None, &q),
            };
            if let Some(t) = table {
                col.columns(0, t, false);
            }
            if let Some(s) = cat.schema(&q) {
                for t in s.tables.iter().chain(s.views.iter()) {
                    col.table(1, t, false);
                }
            }
        }
        let items = col.finish();
        return (!items.is_empty()).then(|| Completion { start, end: caret, prefix, items });
    }

    let want = want_at(ctx);
    let default = cat.default_schema.clone();
    let show_schema = |t: &TableInfo| default.as_deref() != Some(t.schema.as_str());
    let used: Vec<&TableInfo> = refs.iter().filter_map(|r| cat.find(r.schema.as_deref(), &r.name)).collect();
    let (g_col, g_alias, g_table, g_schema, g_kw) = match want {
        Want::Tables => (9, 9, 0, 1, 2),
        Want::Columns => (0, 1, 2, 3, 4),
        Want::Anything => (1, 2, 0, 3, 0),
    };
    if want != Want::Tables {
        let several = used.len() > 1;
        for t in &used {
            col.columns(g_col, t, several);
        }
        for r in &refs {
            if let Some(a) = &r.alias {
                col.add(g_alias, ItemKind::Alias, a, r.name.clone());
            }
        }
        if used.is_empty() && !prefix.is_empty() {
            // No tables yet: columns of the default schema, so `select na` still helps.
            if let Some(d) = default.as_deref().and_then(|d| cat.schema(d)) {
                for t in d.tables.iter().chain(d.views.iter()) {
                    col.columns(g_col + 4, t, true);
                }
            }
        }
    }
    if want != Want::Columns || !prefix.is_empty() {
        for t in cat.all_tables() {
            let g = if show_schema(t) { g_table + 1 } else { g_table };
            col.table(g, t, show_schema(t));
        }
        for s in cat.schemas {
            col.add(g_schema, ItemKind::Schema, &s.name, cat.schema_word().to_string());
        }
    }
    if quote.is_none() && !prefix.is_empty() {
        for kw in sql::KEYWORDS {
            col.add(g_kw + 5, ItemKind::Keyword, kw, String::new());
        }
    }
    let mut items = col.finish();
    // Don't offer exactly what is already typed as the only choice.
    if items.len() == 1 && items[0].insert.eq_ignore_ascii_case(&prefix) && quote.is_none() {
        items.clear();
    }
    (!items.is_empty()).then(|| Completion { start, end: caret, prefix, items })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::ColumnInfo;

    fn table(schema: &str, name: &str, cols: &[(&str, &str)]) -> TableInfo {
        TableInfo {
            schema: schema.into(),
            name: name.into(),
            columns: cols.iter().map(|(n, t)| ColumnInfo { name: n.to_string(), decl_type: t.to_string(), ..Default::default() }).collect(),
            ..Default::default()
        }
    }

    fn catalog() -> Vec<SchemaInfo> {
        vec![
            SchemaInfo {
                name: "public".into(),
                tables: vec![
                    table("public", "orders", &[("id", "integer"), ("customer_id", "integer"), ("quantity", "integer")]),
                    table("public", "customers", &[("id", "integer"), ("name", "text"), ("city", "text")]),
                    table("public", "OrderLog", &[("Event Time", "timestamp")]),
                ],
                views: vec![TableInfo { is_view: true, ..table("public", "order_totals", &[("total", "numeric")]) }],
            },
            SchemaInfo { name: "sales".into(), tables: vec![table("sales", "invoices", &[("amount", "numeric")])], views: vec![] },
        ]
    }

    fn run(text: &str, flavor: Flavor, explicit: bool) -> Option<Completion> {
        let schemas = catalog();
        let cat = Catalog { schemas: &schemas, default_schema: Some("public".into()), flavor };
        let caret = text.find('|').expect("caret");
        let clean = text.replace('|', "");
        complete(&clean, caret, &cat, explicit)
    }

    fn labels(c: &Option<Completion>) -> Vec<String> {
        c.as_ref().map(|c| c.items.iter().map(|i| i.label.clone()).collect()).unwrap_or_default()
    }

    #[test]
    fn tables_after_from_and_join() {
        let c = run("select * from ord|", Flavor::Postgres, false);
        let l = labels(&c);
        assert_eq!(l[0], "orders");
        assert!(l.contains(&"order_totals".to_string()) && l.contains(&"OrderLog".to_string()));
        assert_eq!(c.as_ref().unwrap().start, 14);
        // Mixed-case names get quoted for PostgreSQL.
        let log = c.unwrap().items.into_iter().find(|i| i.label == "OrderLog").unwrap();
        assert_eq!(log.insert, "\"OrderLog\"");
        let l = labels(&run("select * from orders o join c|", Flavor::Postgres, false));
        assert_eq!(l[0], "customers");
        // Other schemas' tables say where they live.
        let c = run("select * from inv|", Flavor::Postgres, false).unwrap();
        assert_eq!((c.items[0].label.as_str(), c.items[0].detail.as_str()), ("invoices", "sales"));
    }

    #[test]
    fn columns_by_alias_table_and_schema() {
        let l = labels(&run("select o.| from orders o", Flavor::Postgres, false));
        assert_eq!(l, vec!["id", "quantity", "customer_id"]);
        let l = labels(&run("select c.na| from orders o join customers as c on c.id = o.customer_id", Flavor::Postgres, false));
        assert_eq!(l, vec!["name"]);
        let l = labels(&run("select customers.ci| from customers", Flavor::Sqlite, false));
        assert_eq!(l, vec!["city"]);
        let l = labels(&run("select * from sales.|", Flavor::Postgres, false));
        assert_eq!(l, vec!["invoices"]);
        let l = labels(&run("select public.orders.q| from public.orders", Flavor::Postgres, false));
        assert_eq!(l, vec!["quantity"]);
    }

    #[test]
    fn columns_of_used_tables_in_where() {
        let c = run("select * from orders o join customers c on c.id = o.customer_id where ci|", Flavor::Sqlite, false).unwrap();
        assert_eq!(c.items[0].label, "city");
        assert_eq!(c.items[0].kind, ItemKind::Column);
        // Columns of several tables say which table they belong to.
        assert!(c.items[0].detail.ends_with("customers"));
        // Columns typed before FROM is written are found from the rest of the statement.
        let l = labels(&run("select qu| from orders", Flavor::Sqlite, false));
        assert_eq!(l[0], "quantity");
        // Ctrl+Space with nothing typed lists the columns.
        let l = labels(&run("select * from customers where |", Flavor::Sqlite, true));
        assert_eq!(&l[..3], &["id", "city", "name"]);
        // INSERT column lists.
        let l = labels(&run("insert into customers (ci|", Flavor::Sqlite, false));
        assert_eq!(l[0], "city");
    }

    #[test]
    fn keywords_quotes_and_quiet_places() {
        let c = run("sel|", Flavor::Sqlite, false).unwrap();
        assert_eq!(c.items[0].insert, "select");
        assert_eq!(run("SEL|", Flavor::Sqlite, false).unwrap().items[0].insert, "SELECT");
        // Nothing inside strings or comments, or before anything is typed.
        assert!(run("select 'ord|'", Flavor::Sqlite, false).is_none());
        assert!(run("-- ord|", Flavor::Sqlite, false).is_none());
        assert!(run("select * from |", Flavor::Sqlite, false).is_none());
        // A started quote is completed in that style.
        let c = run("select * from [ord|", Flavor::Mssql, false).unwrap();
        assert_eq!((c.start, c.items[0].insert.as_str()), (14, "[orders]"));
        let c = run("select \"Ev| from \"OrderLog\"", Flavor::Postgres, false).unwrap();
        assert_eq!(c.items[0].insert, "\"Event Time\"");
        // ClickHouse calls schemas databases and quotes with backticks.
        let c = run("select * from sal|", Flavor::ClickHouse, false).unwrap();
        let s = c.items.iter().find(|i| i.kind == ItemKind::Schema).unwrap();
        assert_eq!((s.label.as_str(), s.detail.as_str()), ("sales", "database"));
        let c = run("select Ev| from OrderLog", Flavor::ClickHouse, false).unwrap();
        assert_eq!(c.items[0].insert, "`Event Time`");
        // Only the statement at the caret counts.
        let l = labels(&run("select * from customers;\nselect o.| from orders o", Flavor::Sqlite, false));
        assert_eq!(l, vec!["id", "quantity", "customer_id"]);
    }
}
