//! Microsoft SQL Server over TDS (port 1433), using a small single-thread
//! runtime so the rest of the app can call it like the other drivers.

use crate::db::{Cell, ColumnInfo, Outcome, RowsPage, SchemaInfo, TableInfo};
use futures_util::TryStreamExt;
use std::cell::{Cell as StdCell, RefCell};
use std::time::{Duration, Instant};
use tiberius::{AuthMethod, Client, ColumnData, Config, EncryptionLevel, FromSql, QueryItem};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

#[derive(Clone, Debug)]
pub struct MsSettings {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
    /// Windows (NTLM) login instead of SQL Server login.
    pub windows_auth: bool,
    /// "required", "on" or "off".
    pub encrypt: String,
    pub trust_cert: bool,
}

impl Default for MsSettings {
    fn default() -> Self {
        MsSettings {
            host: "localhost".into(),
            port: 1433,
            user: "sa".into(),
            password: String::new(),
            database: "master".into(),
            windows_auth: false,
            encrypt: "required".into(),
            trust_cert: true,
        }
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

fn truthy(v: &str) -> bool {
    matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes")
}

impl MsSettings {
    fn apply_option(&mut self, key: &str, value: &str) {
        match key.to_ascii_lowercase().as_str() {
            "database" | "databasename" | "initial catalog" => self.database = value.into(),
            "user" | "username" | "user id" | "uid" => self.user = value.into(),
            "password" | "pwd" => self.password = value.into(),
            "encrypt" => self.encrypt = if truthy(value) || value.eq_ignore_ascii_case("strict") { "required".into() } else { "off".into() },
            "trustservercertificate" => self.trust_cert = truthy(value),
            "integratedsecurity" | "authentication" if truthy(value) || value.eq_ignore_ascii_case("ntlm") => self.windows_auth = true,
            _ => {}
        }
    }

    /// Read `sqlserver://user:password@host:1433/database?encrypt=true&trustServerCertificate=true`
    /// (also `mssql://`), or a JDBC string `jdbc:sqlserver://host:1433;databaseName=…;user=…;password=…`.
    pub fn from_url(url: &str) -> Result<Self, String> {
        let mut s = MsSettings::default();
        if let Some(rest) = url.strip_prefix("jdbc:sqlserver://") {
            let mut parts = rest.split(';');
            let hp = parts.next().unwrap_or("");
            s.set_host_port(hp)?;
            for kv in parts {
                if let Some((k, v)) = kv.split_once('=') {
                    s.apply_option(k.trim(), v.trim());
                }
            }
            return Ok(s);
        }
        let rest = url
            .strip_prefix("sqlserver://")
            .or_else(|| url.strip_prefix("mssql://"))
            .ok_or_else(|| "A SQL Server URL starts with sqlserver://, mssql:// or jdbc:sqlserver://".to_string())?;
        let (main, query) = rest.split_once('?').unwrap_or((rest, ""));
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
        let (hp, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
        s.set_host_port(hp)?;
        if !db.is_empty() {
            s.database = percent_decode(db);
        }
        for kv in query.split('&') {
            if let Some((k, v)) = kv.split_once('=') {
                s.apply_option(k, &percent_decode(v));
            }
        }
        Ok(s)
    }

    fn set_host_port(&mut self, hp: &str) -> Result<(), String> {
        let hp = hp.trim();
        // host:port or host,port (the ADO form).
        match hp.rsplit_once(':').or_else(|| hp.rsplit_once(',')) {
            Some((h, p)) => {
                self.host = h.to_string();
                self.port = p.trim().parse().map_err(|_| format!("Bad port: {p}"))?;
            }
            None if !hp.is_empty() => self.host = hp.to_string(),
            None => {}
        }
        Ok(())
    }

    pub fn label(&self) -> String {
        format!("{}@{}", self.database, self.host)
    }

    pub fn location(&self) -> String {
        format!("{}@{}:{}/{}", self.user, self.host, self.port, self.database)
    }

    fn config(&self, host: &str, port: u16) -> Config {
        let mut c = Config::new();
        c.host(host);
        c.port(port);
        c.database(&self.database);
        c.application_name("Rowcraft");
        #[cfg(windows)]
        c.authentication(if self.windows_auth {
            AuthMethod::windows(&self.user, &self.password)
        } else {
            AuthMethod::sql_server(&self.user, &self.password)
        });
        #[cfg(not(windows))]
        c.authentication(AuthMethod::sql_server(&self.user, &self.password));
        c.encryption(match self.encrypt.as_str() {
            "off" => EncryptionLevel::Off,
            "on" => EncryptionLevel::On,
            _ => EncryptionLevel::Required,
        });
        if self.trust_cert {
            c.trust_cert();
        }
        c
    }
}

/// `[208] Invalid object name 'x'.` like the original's error lines.
pub fn ms_error(e: &tiberius::error::Error) -> String {
    match e {
        tiberius::error::Error::Server(t) => format!("[{}] {}", t.code(), t.message()),
        tiberius::error::Error::Io { .. } | tiberius::error::Error::Tls(_) => format!("[08001] {e}"),
        other => format!("[SQL Server] {other}"),
    }
}

type MsClient = Client<Compat<TcpStream>>;

pub struct MsConn {
    rt: tokio::runtime::Runtime,
    client: RefCell<MsClient>,
    in_tx: StdCell<bool>,
    /// A `SET ROWCOUNT` limit may still be active after a failed statement.
    rowcount_set: StdCell<bool>,
}

async fn open(settings: &MsSettings) -> Result<MsClient, String> {
    if settings.windows_auth && !cfg!(windows) {
        return Err("[28000] Windows (NTLM) login is only available when this app runs on Windows; use a SQL Server login".into());
    }
    let (mut host, mut port) = (settings.host.clone(), settings.port);
    // Azure SQL may redirect the login to another server once.
    for _ in 0..2 {
        let config = settings.config(&host, port);
        let tcp = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(config.get_addr()))
            .await
            .map_err(|_| format!("[08001] Timed out connecting to {host}:{port}"))?
            .map_err(|e| format!("[08001] Cannot reach SQL Server at {host}:{port}: {e}"))?;
        let _ = tcp.set_nodelay(true);
        match Client::connect(config, tcp.compat_write()).await {
            Ok(c) => return Ok(c),
            Err(tiberius::error::Error::Routing { host: h, port: p }) => {
                host = h;
                port = p;
            }
            Err(e) => return Err(ms_error(&e)),
        }
    }
    Err("[08001] Too many redirects while connecting".into())
}

/// Convert one cell to the grid's value type.
fn to_cell(data: &ColumnData<'static>) -> Cell {
    fn text<T: std::fmt::Display>(v: Option<T>) -> Cell {
        v.map(|x| Cell::Text(x.to_string())).unwrap_or(Cell::Null)
    }
    fn chrono_text<'a, T: FromSql<'a> + std::fmt::Display>(d: &'a ColumnData<'static>) -> Cell {
        match T::from_sql(d) {
            Ok(Some(v)) => Cell::Text(v.to_string()),
            _ => Cell::Null,
        }
    }
    match data {
        ColumnData::U8(v) => v.map(|x| Cell::Int(x as i64)).unwrap_or(Cell::Null),
        ColumnData::I16(v) => v.map(|x| Cell::Int(x as i64)).unwrap_or(Cell::Null),
        ColumnData::I32(v) => v.map(|x| Cell::Int(x as i64)).unwrap_or(Cell::Null),
        ColumnData::I64(v) => v.map(Cell::Int).unwrap_or(Cell::Null),
        ColumnData::F32(v) => v.map(|x| Cell::Num(x.to_string())).unwrap_or(Cell::Null),
        ColumnData::F64(v) => v.map(|x| Cell::Num(x.to_string())).unwrap_or(Cell::Null),
        ColumnData::Bit(v) => v.map(|x| Cell::Int(x as i64)).unwrap_or(Cell::Null),
        ColumnData::String(v) => v.as_ref().map(|s| Cell::Text(s.to_string())).unwrap_or(Cell::Null),
        ColumnData::Guid(v) => text(v.as_ref()),
        ColumnData::Binary(v) => v.as_ref().map(|b| Cell::Blob(b.to_vec())).unwrap_or(Cell::Null),
        ColumnData::Numeric(v) => v.map(|n| Cell::Num(n.to_string())).unwrap_or(Cell::Null),
        ColumnData::Xml(v) => text(v.as_ref().map(|x| x.as_ref())),
        ColumnData::DateTime(_) | ColumnData::SmallDateTime(_) | ColumnData::DateTime2(_) => chrono_text::<chrono::NaiveDateTime>(data),
        ColumnData::Date(_) => chrono_text::<chrono::NaiveDate>(data),
        ColumnData::Time(_) => chrono_text::<chrono::NaiveTime>(data),
        ColumnData::DateTimeOffset(_) => chrono_text::<chrono::DateTime<chrono::FixedOffset>>(data),
    }
}

/// Text form of a cell; binary becomes `0x…` (the row-address form).
fn to_text(data: &ColumnData<'static>) -> Option<String> {
    match to_cell(data) {
        Cell::Null => None,
        Cell::Blob(b) => Some(format!("0x{}", b.iter().map(|x| format!("{x:02X}")).collect::<String>())),
        c => Some(c.plain()),
    }
}

/// Queries whose rows can be capped with SET ROWCOUNT without side effects.
fn limitable(sql: &str) -> bool {
    let upper = format!(" {} ", sql.to_ascii_uppercase().split_whitespace().collect::<Vec<_>>().join(" "));
    match crate::sql::first_keyword(sql).as_str() {
        "SELECT" => !upper.contains(" INTO "),
        "WITH" => !["INSERT", "UPDATE", "DELETE", "MERGE", " INTO "].iter().any(|k| upper.contains(&format!(" {} ", k.trim()))),
        _ => false,
    }
}

impl MsConn {
    pub fn connect(settings: MsSettings) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
        let client = rt.block_on(open(&settings))?;
        let c = MsConn { rt, client: RefCell::new(client), in_tx: StdCell::new(false), rowcount_set: StdCell::new(false) };
        c.exec_batch("SET QUOTED_IDENTIFIER ON; SET ANSI_NULLS ON; SET TEXTSIZE 2147483647;")?;
        Ok(c)
    }

    pub fn version(&self) -> String {
        let rows = self
            .text_rows("SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128)), CAST(SERVERPROPERTY('Edition') AS nvarchar(128))")
            .unwrap_or_default();
        match rows.first() {
            Some(r) => format!("SQL Server {}", r.first().cloned().flatten().unwrap_or_default()),
            None => "SQL Server".into(),
        }
    }

    pub fn in_transaction(&self) -> bool {
        self.in_tx.get()
    }

    /// Ask the server whether a transaction is open (after anything that may change it).
    fn update_tx(&self) {
        if let Ok(rows) = self.text_rows_raw("SELECT @@TRANCOUNT") {
            let n: i64 = rows.first().and_then(|r| r.first().cloned().flatten()).and_then(|v| v.parse().ok()).unwrap_or(0);
            self.in_tx.set(n > 0);
        }
    }

    fn reset_rowcount(&self) {
        if self.rowcount_set.get() && self.exec_batch_raw("SET ROWCOUNT 0").is_ok() {
            self.rowcount_set.set(false);
        }
    }

    fn exec_batch_raw(&self, sql: &str) -> Result<(), String> {
        let mut client = self.client.borrow_mut();
        self.rt.block_on(async {
            let mut s = client.simple_query(sql).await.map_err(|e| ms_error(&e))?;
            while s.try_next().await.map_err(|e| ms_error(&e))?.is_some() {}
            Ok(())
        })
    }

    pub fn exec_batch(&self, sql: &str) -> Result<(), String> {
        self.reset_rowcount();
        let r = self.exec_batch_raw(sql);
        self.update_tx();
        r
    }

    fn text_rows_raw(&self, sql: &str) -> Result<Vec<Vec<Option<String>>>, String> {
        let mut client = self.client.borrow_mut();
        self.rt.block_on(async {
            let mut s = client.simple_query(sql).await.map_err(|e| ms_error(&e))?;
            let mut out = Vec::new();
            let mut first_set = true;
            while let Some(item) = s.try_next().await.map_err(|e| ms_error(&e))? {
                match item {
                    QueryItem::Metadata(m) if m.result_index() > 0 => first_set = false,
                    QueryItem::Row(r) if first_set => out.push(r.cells().map(|(_, d)| to_text(d)).collect()),
                    _ => {}
                }
            }
            Ok(out)
        })
    }

    /// Every value of a catalog query (first result set) as text.
    pub fn text_rows(&self, sql: &str) -> Result<Vec<Vec<Option<String>>>, String> {
        self.reset_rowcount();
        self.text_rows_raw(sql)
    }

    /// Run one statement (or T-SQL batch) and read up to one page of its first result set.
    pub fn run(&self, sql: &str, skip: usize, page_size: usize, with_key: bool) -> Result<Outcome, String> {
        self.reset_rowcount();
        let t0 = Instant::now();
        let body = sql.trim().trim_end_matches(';').trim_end();
        let lead = crate::sql::first_keyword(body);
        if matches!(lead.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE") {
            let r = {
                let mut client = self.client.borrow_mut();
                self.rt.block_on(client.execute(body, &[])).map_err(|e| ms_error(&e))
            };
            self.update_tx();
            let n: u64 = r?.rows_affected().iter().sum();
            return Ok(Outcome::Affected { rows: n as usize, elapsed: t0.elapsed() });
        }
        // Cap plain queries on the server so a huge table isn't sent in full.
        let batch = if page_size != 0 && limitable(body) {
            self.rowcount_set.set(true);
            format!("SET ROWCOUNT {};\n{body}", skip + page_size + 1)
        } else {
            body.to_string()
        };
        let result = {
            let mut client = self.client.borrow_mut();
            self.rt.block_on(async {
                let mut stream = client.simple_query(batch).await.map_err(|e| ms_error(&e))?;
                let mut columns: Option<Vec<String>> = None;
                let mut exec = None;
                let mut rows = Vec::new();
                let mut keys = Vec::new();
                let mut index = 0usize;
                let mut has_more = false;
                // Read the whole reply so the connection is ready for the next query,
                // keeping only one page of the first result set.
                while let Some(item) = stream.try_next().await.map_err(|e| ms_error(&e))? {
                    if exec.is_none() {
                        exec = Some(t0.elapsed());
                    }
                    match item {
                        QueryItem::Metadata(m) => {
                            if columns.is_none() {
                                let mut names: Vec<String> = m.columns().iter().map(|c| c.name().to_string()).collect();
                                if with_key && !names.is_empty() {
                                    names.remove(0);
                                }
                                columns = Some(names);
                            }
                        }
                        QueryItem::Row(r) if r.result_index() == 0 => {
                            if index < skip {
                                index += 1;
                                continue;
                            }
                            if page_size != 0 && rows.len() >= page_size {
                                has_more = true;
                                continue;
                            }
                            let cells: Vec<&ColumnData<'static>> = r.cells().map(|(_, d)| d).collect();
                            keys.push(if with_key { cells.first().and_then(|d| to_text(d)) } else { None });
                            rows.push(cells.iter().skip(usize::from(with_key)).map(|d| to_cell(d)).collect::<Vec<_>>());
                            index += 1;
                        }
                        _ => {}
                    }
                }
                let exec = exec.unwrap_or_else(|| t0.elapsed());
                Ok::<_, String>(match columns {
                    Some(columns) => Outcome::Rows(RowsPage { columns, rows, keys, start: skip, has_more, exec, fetch: t0.elapsed().saturating_sub(exec) }),
                    None => Outcome::Done { elapsed: t0.elapsed() },
                })
            })
        };
        self.reset_rowcount();
        if matches!(lead.as_str(), "BEGIN" | "COMMIT" | "ROLLBACK" | "SAVE" | "SET" | "EXEC" | "EXECUTE") {
            self.update_tx();
        }
        result
    }

    /// Count rows; falls back to reading them when the query can't be a subquery
    /// (for example an ORDER BY without TOP).
    pub fn count_rows(&self, sql: &str) -> Result<i64, String> {
        let body = sql.trim().trim_end_matches(';');
        match self.text_rows(&format!("SELECT COUNT_BIG(*) FROM (\n{body}\n) AS q")) {
            Ok(r) => r.first().and_then(|r| r.first().cloned().flatten()).and_then(|v| v.parse().ok()).ok_or_else(|| "No count".into()),
            Err(_) => match self.run(body, 0, 0, false)? {
                Outcome::Rows(p) => Ok(p.rows.len() as i64),
                _ => Ok(0),
            },
        }
    }

    /// Execute a generated edit statement.
    pub fn exec(&self, sql: &str) -> Result<usize, String> {
        self.reset_rowcount();
        let r = {
            let mut client = self.client.borrow_mut();
            self.rt.block_on(client.execute(sql, &[])).map_err(|e| ms_error(&e))
        };
        self.update_tx();
        Ok(r?.rows_affected().iter().sum::<u64>() as usize)
    }
}

const SKIP_SCHEMAS: &str = "('sys','INFORMATION_SCHEMA','guest')";

/// Schemas of the current database with their tables, views, columns, keys,
/// indexes and triggers.
pub fn introspect(c: &MsConn) -> Result<Vec<SchemaInfo>, String> {
    let s = |v: &Option<String>| v.clone().unwrap_or_default();
    let mut schemas: Vec<SchemaInfo> = c
        .text_rows(&format!(
            "SELECT s.name FROM sys.schemas s WHERE s.name NOT IN {SKIP_SCHEMAS} AND s.name NOT LIKE 'db[_]%' \
             ORDER BY CASE WHEN s.name = SCHEMA_NAME() THEN 0 ELSE 1 END, s.name"
        ))?
        .iter()
        .map(|r| SchemaInfo { name: s(&r[0]), ..Default::default() })
        .collect();
    let mut tables: Vec<TableInfo> = c
        .text_rows(
            "SELECT s.name, o.name, RTRIM(o.type), CASE WHEN o.type = 'V' THEN OBJECT_DEFINITION(o.object_id) END \
             FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id \
             WHERE o.type IN ('U','V') AND o.is_ms_shipped = 0 ORDER BY s.name, o.name",
        )?
        .iter()
        .map(|r| {
            let is_view = s(&r[2]) == "V";
            TableInfo { schema: s(&r[0]), name: s(&r[1]), is_view, sql: s(&r[3]), has_row_key: !is_view, ..Default::default() }
        })
        .collect();
    let pos = |tables: &Vec<TableInfo>, sch: &str, t: &str| tables.iter().position(|x| x.schema == sch && x.name == t);
    for r in c.text_rows(
        "SELECT s.name, o.name, c.name, \
           TYPE_NAME(c.user_type_id) + CASE \
             WHEN TYPE_NAME(c.user_type_id) IN ('varchar','char','varbinary','binary') THEN '(' + CASE WHEN c.max_length = -1 THEN 'max' ELSE CAST(c.max_length AS varchar(10)) END + ')' \
             WHEN TYPE_NAME(c.user_type_id) IN ('nvarchar','nchar') THEN '(' + CASE WHEN c.max_length = -1 THEN 'max' ELSE CAST(c.max_length / 2 AS varchar(10)) END + ')' \
             WHEN TYPE_NAME(c.user_type_id) IN ('decimal','numeric') THEN '(' + CAST(c.precision AS varchar(10)) + ',' + CAST(c.scale AS varchar(10)) + ')' \
             ELSE '' END + CASE WHEN c.is_identity = 1 THEN ' identity' ELSE '' END, \
           c.is_nullable, OBJECT_DEFINITION(c.default_object_id), \
           CASE WHEN EXISTS (SELECT 1 FROM sys.index_columns ic JOIN sys.indexes i ON i.object_id = ic.object_id AND i.index_id = ic.index_id \
                             WHERE i.is_primary_key = 1 AND ic.object_id = c.object_id AND ic.column_id = c.column_id) THEN 1 ELSE 0 END \
         FROM sys.columns c JOIN sys.objects o ON o.object_id = c.object_id JOIN sys.schemas s ON s.schema_id = o.schema_id \
         WHERE o.type IN ('U','V') AND o.is_ms_shipped = 0 ORDER BY s.name, o.name, c.column_id",
    )? {
        if let Some(i) = pos(&tables, &s(&r[0]), &s(&r[1])) {
            tables[i].columns.push(ColumnInfo { name: s(&r[2]), decl_type: s(&r[3]), not_null: s(&r[4]) == "0", default: r[5].clone(), pk: s(&r[6]) == "1" });
        }
    }
    for r in c.text_rows(
        "SELECT s.name, o.name, i.name FROM sys.indexes i JOIN sys.objects o ON o.object_id = i.object_id \
         JOIN sys.schemas s ON s.schema_id = o.schema_id WHERE i.name IS NOT NULL AND o.type = 'U' AND o.is_ms_shipped = 0 ORDER BY i.name",
    )? {
        if let Some(i) = pos(&tables, &s(&r[0]), &s(&r[1])) {
            tables[i].indexes.push(s(&r[2]));
        }
    }
    for r in c.text_rows(
        "SELECT s.name, o.name, fk.name, rs.name + '.' + ro.name FROM sys.foreign_keys fk \
         JOIN sys.objects o ON o.object_id = fk.parent_object_id JOIN sys.schemas s ON s.schema_id = o.schema_id \
         JOIN sys.objects ro ON ro.object_id = fk.referenced_object_id JOIN sys.schemas rs ON rs.schema_id = ro.schema_id ORDER BY fk.name",
    )? {
        if let Some(i) = pos(&tables, &s(&r[0]), &s(&r[1])) {
            tables[i].foreign_keys.push(format!("{} → {}", s(&r[2]), s(&r[3])));
        }
    }
    for r in c.text_rows(
        "SELECT s.name, o.name, t.name FROM sys.triggers t JOIN sys.objects o ON o.object_id = t.parent_id \
         JOIN sys.schemas s ON s.schema_id = o.schema_id ORDER BY t.name",
    )? {
        if let Some(i) = pos(&tables, &s(&r[0]), &s(&r[1])) {
            tables[i].triggers.push(s(&r[2]));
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
    fn urls_and_values() {
        let s = MsSettings::from_url("sqlserver://ann:p%40ss@db.example.com:14330/shop?encrypt=false&trustServerCertificate=false").unwrap();
        assert_eq!(
            (s.user.as_str(), s.password.as_str(), s.host.as_str(), s.port, s.database.as_str(), s.encrypt.as_str(), s.trust_cert),
            ("ann", "p@ss", "db.example.com", 14330, "shop", "off", false)
        );
        let s = MsSettings::from_url("jdbc:sqlserver://sql1:1433;databaseName=sales;user=bob;password=x;encrypt=true").unwrap();
        assert_eq!((s.host.as_str(), s.port, s.database.as_str(), s.user.as_str(), s.password.as_str(), s.encrypt.as_str()), ("sql1", 1433, "sales", "bob", "x", "required"));
        let s = MsSettings::from_url("mssql://localhost").unwrap();
        assert_eq!((s.port, s.user.as_str(), s.database.as_str()), (1433, "sa", "master"));
        assert_eq!(to_cell(&ColumnData::I32(Some(7))), Cell::Int(7));
        assert_eq!(to_cell(&ColumnData::Bit(Some(true))), Cell::Int(1));
        assert_eq!(to_cell(&ColumnData::String(None)), Cell::Null);
        assert_eq!(to_text(&ColumnData::Binary(Some(vec![0x01, 0xAB].into()))), Some("0x01AB".into()));
        assert!(limitable("select * from t order by id"));
        assert!(!limitable("select * into t2 from t"));
        assert!(!limitable("with x as (select 1 a) delete from t where id in (select a from x)"));
    }
}
