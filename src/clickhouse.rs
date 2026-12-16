//! ClickHouse over its HTTP interface (port 8123, or 8443 with HTTPS).
//! Results are read as JSONCompactEachRowWithNamesAndTypes: one JSON array of
//! column names, one of column types, then one array per row.

use crate::db::{Cell, Outcome, RowsPage};
use std::io::{BufRead, BufReader};
use std::time::{Duration, Instant};

const FORMAT: &str = "JSONCompactEachRowWithNamesAndTypes";
/// ClickHouse error code for a syntax error.
const SYNTAX_ERROR: &str = "[62]";

#[derive(Clone, Debug)]
pub struct ChSettings {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
    pub https: bool,
}

impl Default for ChSettings {
    fn default() -> Self {
        ChSettings { host: "localhost".into(), port: 8123, user: "default".into(), password: String::new(), database: "default".into(), https: false }
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && s.is_char_boundary(i + 1) && s.is_char_boundary(i + 3) {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

impl ChSettings {
    /// Read `clickhouse://user:password@host:port/database?secure=true`.
    /// Port 8443 or `secure=true` switches to HTTPS.
    pub fn from_url(url: &str) -> Result<Self, String> {
        let rest = url
            .strip_prefix("clickhouse://")
            .or_else(|| url.strip_prefix("ch://"))
            .ok_or_else(|| "A ClickHouse URL starts with clickhouse://".to_string())?;
        let mut s = ChSettings::default();
        let (main, query) = match rest.split_once('?') {
            Some((m, q)) => (m, q),
            None => (rest, ""),
        };
        let (auth, hostpart) = match main.rsplit_once('@') {
            Some((a, h)) => (Some(a), h),
            None => (None, main),
        };
        if let Some(a) = auth {
            match a.split_once(':') {
                Some((u, p)) => {
                    s.user = percent_decode(u);
                    s.password = percent_decode(p);
                }
                None => s.user = percent_decode(a),
            }
        }
        let (hp, db) = match hostpart.split_once('/') {
            Some((h, d)) => (h, d),
            None => (hostpart, ""),
        };
        if !db.is_empty() {
            s.database = percent_decode(db);
        }
        match hp.rsplit_once(':') {
            Some((h, p)) => {
                s.host = h.to_string();
                s.port = p.parse().map_err(|_| format!("Bad port: {p}"))?;
            }
            None if !hp.is_empty() => s.host = hp.to_string(),
            None => {}
        }
        s.https = s.port == 8443;
        for kv in query.split('&') {
            if let Some((k, v)) = kv.split_once('=') {
                if k == "secure" || k == "ssl" {
                    s.https = v == "true" || v == "1";
                    if s.https && !hp.contains(':') {
                        s.port = 8443;
                    }
                }
            }
        }
        Ok(s)
    }

    pub fn label(&self) -> String {
        format!("{}@{}", self.database, self.host)
    }

    pub fn location(&self) -> String {
        format!("{}@{}:{}/{}{}", self.user, self.host, self.port, self.database, if self.https { " (https)" } else { "" })
    }
}

/// `Code: 60. DB::Exception: … (UNKNOWN_TABLE) (version 24.3.1)` → `[60] DB::Exception: … (UNKNOWN_TABLE)`.
pub fn ch_error(body: &str) -> String {
    let text = body.trim();
    let text = match text.rfind(" (version ") {
        Some(p) if text.ends_with(')') => &text[..p],
        _ => text,
    };
    if let Some(rest) = text.strip_prefix("Code: ") {
        if let Some((code, msg)) = rest.split_once(". ") {
            return format!("[{code}] {}", msg.trim());
        }
    }
    format!("[ClickHouse] {text}")
}

pub struct ChClient {
    pub settings: ChSettings,
    agent: ureq::Agent,
}

/// How a ClickHouse column's JSON values should be read.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ChKind {
    Int,
    Num,
    Bool,
    Other,
}

fn ch_kind(type_name: &str) -> ChKind {
    let mut t = type_name.trim();
    loop {
        if let Some(inner) = t.strip_prefix("Nullable(").or_else(|| t.strip_prefix("LowCardinality(")) {
            t = inner.strip_suffix(')').unwrap_or(inner);
        } else {
            break;
        }
    }
    if t.starts_with("Int") || t.starts_with("UInt") {
        ChKind::Int
    } else if t.starts_with("Float") || t.starts_with("Decimal") {
        ChKind::Num
    } else if t == "Bool" {
        ChKind::Bool
    } else {
        ChKind::Other
    }
}

fn to_cell(v: &serde_json::Value, kind: ChKind) -> Cell {
    use serde_json::Value;
    match v {
        Value::Null => Cell::Null,
        Value::String(s) => match kind {
            ChKind::Int => s.parse().map(Cell::Int).unwrap_or_else(|_| Cell::Num(s.clone())),
            ChKind::Num => Cell::Num(s.clone()),
            _ => Cell::Text(s.clone()),
        },
        Value::Number(n) => match (kind, n.as_i64()) {
            (ChKind::Int, Some(i)) => Cell::Int(i),
            _ => Cell::Num(n.to_string()),
        },
        Value::Bool(b) => Cell::Text(b.to_string()),
        other => Cell::Text(other.to_string()),
    }
}

fn to_text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

fn parse_line(line: &str) -> Result<Vec<serde_json::Value>, String> {
    match serde_json::from_str::<serde_json::Value>(line) {
        Ok(serde_json::Value::Array(a)) => Ok(a),
        // An error can arrive in the middle of a streamed result.
        _ if line.contains("Code: ") => Err(ch_error(&line[line.find("Code: ").unwrap_or(0)..])),
        _ => Err(format!("[ClickHouse] Unexpected response: {}", line.chars().take(200).collect::<String>())),
    }
}

fn pageable(sql: &str) -> bool {
    matches!(crate::sql::first_keyword(sql).as_str(), "SELECT" | "WITH")
}

impl ChClient {
    pub fn connect(settings: ChSettings) -> Result<Self, String> {
        let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout_read(Duration::from_secs(600)).build();
        let c = ChClient { settings, agent };
        c.version()?;
        Ok(c)
    }

    pub fn version(&self) -> Result<String, String> {
        Ok(self.text_rows("SELECT version()")?.into_iter().next().and_then(|r| r.into_iter().next().flatten()).unwrap_or_default())
    }

    fn post(&self, sql: &str) -> Result<ureq::Response, String> {
        let s = &self.settings;
        let url = format!(
            "{}://{}:{}/?database={}&default_format={FORMAT}&output_format_json_quote_64bit_integers=1",
            if s.https { "https" } else { "http" },
            s.host,
            s.port,
            percent_encode(&s.database)
        );
        let mut req = self.agent.post(&url).set("X-ClickHouse-User", &s.user);
        if !s.password.is_empty() {
            req = req.set("X-ClickHouse-Key", &s.password);
        }
        match req.send_string(sql) {
            Ok(r) => Ok(r),
            Err(ureq::Error::Status(_, r)) => Err(ch_error(&r.into_string().unwrap_or_default())),
            Err(ureq::Error::Transport(t)) => {
                let detail = std::error::Error::source(&t)
                    .map(|e| e.to_string())
                    .or_else(|| t.message().map(String::from))
                    .unwrap_or_else(|| t.kind().to_string());
                Err(format!("[08001] Cannot reach ClickHouse at {}:{}: {detail}", s.host, s.port))
            }
        }
    }

    /// Every value of a catalog query as text.
    pub fn text_rows(&self, sql: &str) -> Result<Vec<Vec<Option<String>>>, String> {
        let resp = self.post(sql)?;
        let mut out = Vec::new();
        for (i, line) in BufReader::new(resp.into_reader()).lines().enumerate() {
            let line = line.map_err(|e| format!("[ClickHouse] {e}"))?;
            if i < 2 || line.trim().is_empty() {
                continue; // names and types
            }
            out.push(parse_line(&line)?.iter().map(to_text).collect());
        }
        Ok(out)
    }

    /// Run one statement and read up to one page of its rows.
    pub fn run(&self, sql: &str, skip: usize, page_size: usize, with_key: bool) -> Result<Outcome, String> {
        let t0 = Instant::now();
        let body = sql.trim().trim_end_matches(';').trim_end();
        let mut server_paged = false;
        let resp = if page_size != 0 && pageable(body) {
            let wrapped = format!("SELECT * FROM (\n{body}\n) LIMIT {} OFFSET {skip}", page_size + 1);
            match self.post(&wrapped) {
                Ok(r) => {
                    server_paged = true;
                    r
                }
                // e.g. a query ending in FORMAT or SETTINGS can't be wrapped.
                Err(e) if e.starts_with(SYNTAX_ERROR) => self.post(body)?,
                Err(e) => return Err(e),
            }
        } else {
            self.post(body)?
        };
        let written: Option<usize> = resp
            .header("X-ClickHouse-Summary")
            .and_then(|h| serde_json::from_str::<serde_json::Value>(h).ok())
            .and_then(|v| v.get("written_rows").and_then(|w| w.as_str().and_then(|s| s.parse().ok()).or_else(|| w.as_u64().map(|n| n as usize))));
        let mut lines = BufReader::new(resp.into_reader()).lines();
        let first = lines.next().transpose().map_err(|e| format!("[ClickHouse] {e}"))?;
        let exec = t0.elapsed();
        let Some(names_line) = first.filter(|l| !l.trim().is_empty()) else {
            let lead = crate::sql::first_keyword(body);
            return Ok(if lead == "INSERT" || lead == "DELETE" || lead == "UPDATE" {
                Outcome::Affected { rows: written.unwrap_or(0), elapsed: exec }
            } else {
                Outcome::Done { elapsed: exec }
            });
        };
        let mut columns: Vec<String> = parse_line(&names_line)?.iter().map(|v| to_text(v).unwrap_or_default()).collect();
        let types_line = lines.next().transpose().map_err(|e| format!("[ClickHouse] {e}"))?.unwrap_or_default();
        let kinds: Vec<ChKind> = parse_line(&types_line).map(|t| t.iter().map(|v| ch_kind(&to_text(v).unwrap_or_default())).collect()).unwrap_or_default();
        let data_start = usize::from(with_key);
        if with_key && !columns.is_empty() {
            columns.remove(0);
        }
        let mut rows = Vec::new();
        let mut keys = Vec::new();
        let mut index = 0usize;
        let mut has_more = false;
        for line in lines {
            let line = line.map_err(|e| format!("[ClickHouse] {e}"))?;
            if line.trim().is_empty() {
                continue;
            }
            if !server_paged && index < skip {
                index += 1;
                continue;
            }
            if page_size != 0 && rows.len() >= page_size {
                has_more = true;
                break;
            }
            let values = parse_line(&line)?;
            keys.push(if with_key { values.first().and_then(to_text) } else { None });
            rows.push(values.iter().enumerate().skip(data_start).map(|(i, v)| to_cell(v, kinds.get(i).copied().unwrap_or(ChKind::Other))).collect());
            index += 1;
        }
        let fetch = t0.elapsed().saturating_sub(exec);
        Ok(Outcome::Rows(RowsPage { columns, rows, keys, start: skip, has_more, exec, fetch }))
    }
}

const SKIP_DBS: &str = "('system','INFORMATION_SCHEMA','information_schema')";

/// Databases (shown as schemas), tables, views, columns and skipping indexes.
pub fn introspect(c: &ChClient) -> Result<Vec<crate::db::SchemaInfo>, String> {
    use crate::db::{ColumnInfo, SchemaInfo, TableInfo};
    let s = |v: &Option<String>| v.clone().unwrap_or_default();
    let current = crate::sql::quote_literal(&c.settings.database.replace('\\', "\\\\"));
    let mut schemas: Vec<SchemaInfo> = c
        .text_rows(&format!("SELECT name FROM system.databases WHERE name NOT IN {SKIP_DBS} ORDER BY name = {current} DESC, name"))?
        .iter()
        .map(|r| SchemaInfo { name: s(&r[0]), ..Default::default() })
        .collect();
    let mut tables: Vec<TableInfo> = c
        .text_rows(&format!(
            "SELECT database, name, engine, create_table_query FROM system.tables \
             WHERE database NOT IN {SKIP_DBS} AND NOT is_temporary ORDER BY database, lower(name)"
        ))?
        .iter()
        .map(|r| {
            let engine = s(&r[2]);
            let is_view = matches!(engine.as_str(), "View" | "MaterializedView" | "LiveView" | "WindowView");
            TableInfo { schema: s(&r[0]), name: s(&r[1]), is_view, sql: s(&r[3]), note: engine, has_row_key: false, ..Default::default() }
        })
        .collect();
    let pos = |tables: &Vec<TableInfo>, db: &str, t: &str| tables.iter().position(|x| x.schema == db && x.name == t);
    for r in c.text_rows(&format!(
        "SELECT database, table, name, type, default_kind, default_expression, is_in_primary_key \
         FROM system.columns WHERE database NOT IN {SKIP_DBS} ORDER BY database, table, position"
    ))? {
        if let Some(i) = pos(&tables, &s(&r[0]), &s(&r[1])) {
            let (kind, expr) = (s(&r[4]), s(&r[5]));
            let default = if kind.is_empty() || expr.is_empty() {
                None
            } else if kind == "DEFAULT" {
                Some(expr)
            } else {
                Some(format!("{kind} {expr}"))
            };
            let ty = s(&r[3]);
            tables[i].columns.push(ColumnInfo { name: s(&r[2]), not_null: !ty.starts_with("Nullable("), decl_type: ty, default, pk: s(&r[6]) == "1" });
        }
    }
    // Skipping indexes exist only on newer servers; ignore the query failing.
    if let Ok(rows) = c.text_rows(&format!("SELECT database, table, name, type, expr FROM system.data_skipping_indices WHERE database NOT IN {SKIP_DBS} ORDER BY name")) {
        for r in rows {
            if let Some(i) = pos(&tables, &s(&r[0]), &s(&r[1])) {
                tables[i].indexes.push(format!("{} ({}: {})", s(&r[2]), s(&r[3]), s(&r[4])));
            }
        }
    }
    for t in tables {
        if let Some(sc) = schemas.iter_mut().find(|sc| sc.name == t.schema) {
            if t.is_view {
                sc.views.push(t);
            } else {
                sc.tables.push(t);
            }
        }
    }
    Ok(schemas)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_errors_and_values() {
        let s = ChSettings::from_url("clickhouse://ann:p%40ss@ch.example.com:8443/logs").unwrap();
        assert_eq!((s.user.as_str(), s.password.as_str(), s.host.as_str(), s.port, s.database.as_str(), s.https), ("ann", "p@ss", "ch.example.com", 8443, "logs", true));
        let s = ChSettings::from_url("clickhouse://localhost").unwrap();
        assert_eq!((s.port, s.https, s.user.as_str()), (8123, false, "default"));
        let s = ChSettings::from_url("clickhouse://h/db?secure=true").unwrap();
        assert_eq!((s.port, s.https), (8443, true));
        assert_eq!(
            ch_error("Code: 60. DB::Exception: Table default.x does not exist. (UNKNOWN_TABLE) (version 24.3.1.2672 (official build))\n"),
            "[60] DB::Exception: Table default.x does not exist. (UNKNOWN_TABLE)"
        );
        assert_eq!(ch_kind("Nullable(UInt64)"), ChKind::Int);
        assert_eq!(ch_kind("LowCardinality(Nullable(String))"), ChKind::Other);
        assert_eq!(ch_kind("Decimal(18, 4)"), ChKind::Num);
        let row = parse_line(r#"["18446744073709551615", 42, 1.5, null, [1,2], true]"#).unwrap();
        assert_eq!(to_cell(&row[0], ChKind::Int), Cell::Num("18446744073709551615".into()));
        assert_eq!(to_cell(&row[1], ChKind::Int), Cell::Int(42));
        assert_eq!(to_cell(&row[2], ChKind::Num), Cell::Num("1.5".into()));
        assert_eq!(to_cell(&row[3], ChKind::Other), Cell::Null);
        assert_eq!(to_cell(&row[4], ChKind::Other), Cell::Text("[1,2]".into()));
        assert_eq!(to_cell(&row[5], ChKind::Bool), Cell::Text("true".into()));
        assert!(parse_line("Code: 241. DB::Exception: Memory limit exceeded").unwrap_err().starts_with("[241]"));
    }

    /// Answer `n` HTTP requests the way ClickHouse would, then stop.
    fn stand_in(replies: Vec<(u16, &'static str, &'static str)>) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for (status, extra_header, body) in replies {
                let (mut sock, _) = listener.accept().unwrap();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                // Read headers, then the body by Content-Length.
                loop {
                    let n = sock.read(&mut chunk).unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(p) = text.find("\r\n\r\n") {
                        let len: usize = text
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
                            .unwrap_or(0);
                        if buf.len() >= p + 4 + len {
                            seen.push(text);
                            break;
                        }
                    }
                }
                let reason = if status == 200 { "OK" } else { "Error" };
                let resp = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n{extra_header}\r\n{body}", body.len());
                sock.write_all(resp.as_bytes()).unwrap();
            }
            seen
        });
        (port, h)
    }

    #[test]
    fn talks_to_a_server() {
        let rows = "[\"n\",\"name\"]\n[\"UInt64\",\"Nullable(String)\"]\n[\"1\",\"a\"]\n[\"2\",null]\n[\"3\",\"c\"]\n";
        let (port, h) = stand_in(vec![
            (200, "", "[\"version()\"]\n[\"String\"]\n[\"24.8.1.1\"]\n"),
            (200, "", rows),
            (200, "X-ClickHouse-Summary: {\"read_rows\":\"0\",\"written_rows\":\"3\"}\r\n", ""),
            (404, "", "Code: 60. DB::Exception: Table default.nope does not exist. (UNKNOWN_TABLE) (version 24.8.1.1)\n"),
        ]);
        let c = ChClient::connect(ChSettings { port, user: "ann".into(), password: "pw".into(), ..Default::default() }).unwrap();
        // Page size 2: the server sends 3 rows (2 + 1 peek), so another page exists.
        let Outcome::Rows(p) = c.run("select n, name from t;", 0, 2, false).unwrap() else { panic!() };
        assert_eq!(p.columns, vec!["n", "name"]);
        assert_eq!(p.rows, vec![vec![Cell::Int(1), Cell::Text("a".into())], vec![Cell::Int(2), Cell::Null]]);
        assert!(p.has_more);
        let Outcome::Affected { rows, .. } = c.run("insert into t values (4,'d'),(5,'e'),(6,'f')", 0, 500, false).unwrap() else { panic!() };
        assert_eq!(rows, 3);
        let e = c.run("select * from nope", 0, 500, false).unwrap_err();
        assert_eq!(e, "[60] DB::Exception: Table default.nope does not exist. (UNKNOWN_TABLE)");
        let seen = h.join().unwrap();
        assert!(seen[0].contains("x-clickhouse-user: ann") || seen[0].contains("X-ClickHouse-User: ann"));
        assert!(seen[1].contains("SELECT * FROM (\nselect n, name from t\n) LIMIT 3 OFFSET 0"));
        assert!(seen[1].contains("default_format=JSONCompactEachRowWithNamesAndTypes"));
    }
}
