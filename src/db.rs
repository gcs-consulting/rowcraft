//! Data sources (SQLite files and PostgreSQL servers), schema introspection
//! and query execution.

use crate::clickhouse::{ChClient, ChSettings};
use crate::mssql::{MsConn, MsSettings};
use rusqlite::types::ValueRef;
use std::cell::{Cell as StdCell, RefCell};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Page size used by the results grid (DataGridSettings.DEFAULT_PAGE_SIZE).
pub const DEFAULT_PAGE_SIZE: usize = 500;

#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    Real(f64),
    /// Exact numeric text (PostgreSQL numeric / float), shown as given.
    Num(String),
    Text(String),
    Blob(Vec<u8>),
}

impl Cell {
    pub fn from_ref(v: ValueRef<'_>) -> Self {
        match v {
            ValueRef::Null => Cell::Null,
            ValueRef::Integer(i) => Cell::Int(i),
            ValueRef::Real(f) => Cell::Real(f),
            ValueRef::Text(t) => Cell::Text(String::from_utf8_lossy(t).into_owned()),
            ValueRef::Blob(b) => Cell::Blob(b.to_vec()),
        }
    }

    /// A PostgreSQL value in text form, typed by its column type.
    pub fn from_pg_text(v: Option<&str>, kind: PgKind) -> Self {
        let Some(s) = v else { return Cell::Null };
        match kind {
            PgKind::Int => s.parse().map(Cell::Int).unwrap_or_else(|_| Cell::Num(s.into())),
            PgKind::Num => Cell::Num(s.into()),
            PgKind::Bool => Cell::Text(match s {
                "t" => "true".into(),
                "f" => "false".into(),
                o => o.into(),
            }),
            PgKind::Other => Cell::Text(s.into()),
        }
    }

    pub fn display(&self) -> String {
        match self {
            Cell::Null => "<null>".into(),
            Cell::Int(i) => i.to_string(),
            Cell::Real(f) => {
                if f.fract() == 0.0 && f.abs() < 1e15 {
                    format!("{f:.1}")
                } else {
                    f.to_string()
                }
            }
            Cell::Num(s) | Cell::Text(s) => s.clone(),
            Cell::Blob(b) => {
                let hex: String = b.iter().take(32).map(|x| format!("{x:02X}")).collect();
                if b.len() > 32 {
                    format!("0x{hex}…")
                } else {
                    format!("0x{hex}")
                }
            }
        }
    }

    /// Value for CSV / clipboard (NULL becomes empty).
    pub fn plain(&self) -> String {
        match self {
            Cell::Null => String::new(),
            other => other.display(),
        }
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self, Cell::Int(_) | Cell::Real(_) | Cell::Num(_))
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Cell::Int(i) => Some(*i as f64),
            Cell::Real(f) => Some(*f),
            Cell::Num(s) => s.parse().ok(),
            _ => None,
        }
    }

    pub fn cmp_sql(&self, other: &Cell) -> std::cmp::Ordering {
        use std::cmp::Ordering::*;
        fn rank(c: &Cell) -> u8 {
            match c {
                Cell::Null => 0,
                Cell::Int(_) | Cell::Real(_) | Cell::Num(_) => 1,
                Cell::Text(_) => 2,
                Cell::Blob(_) => 3,
            }
        }
        match (self, other) {
            (Cell::Int(a), Cell::Int(b)) => a.cmp(b),
            (Cell::Text(a), Cell::Text(b)) => a.cmp(b),
            (Cell::Blob(a), Cell::Blob(b)) => a.cmp(b),
            (a, b) if a.is_numeric() && b.is_numeric() => a.as_f64().partial_cmp(&b.as_f64()).unwrap_or(Equal),
            _ => rank(self).cmp(&rank(other)),
        }
    }
}

/// How a PostgreSQL column's text should be read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PgKind {
    Int,
    Num,
    Bool,
    Other,
}

fn pg_kind(t: &postgres::types::Type) -> PgKind {
    use postgres::types::Type;
    if [Type::INT2, Type::INT4, Type::INT8, Type::OID].contains(t) {
        PgKind::Int
    } else if [Type::FLOAT4, Type::FLOAT8, Type::NUMERIC, Type::MONEY].contains(t) {
        PgKind::Num
    } else if *t == Type::BOOL {
        PgKind::Bool
    } else {
        PgKind::Other
    }
}

#[derive(Clone, Debug, Default)]
pub struct ColumnInfo {
    pub name: String,
    pub decl_type: String,
    pub not_null: bool,
    pub default: Option<String>,
    pub pk: bool,
}

#[derive(Clone, Debug, Default)]
pub struct TableInfo {
    pub schema: String,
    pub name: String,
    pub is_view: bool,
    pub columns: Vec<ColumnInfo>,
    pub indexes: Vec<String>,
    pub foreign_keys: Vec<String>,
    pub triggers: Vec<String>,
    pub sql: String,
    /// Rows can be addressed (SQLite rowid / PostgreSQL ctid), so data is editable.
    pub has_row_key: bool,
    /// Extra detail shown next to the name (ClickHouse table engine).
    pub note: String,
}

impl TableInfo {
    /// `"schema"."table"`.
    pub fn qualified(&self) -> String {
        format!("{}.{}", crate::sql::quote_ident(&self.schema), crate::sql::quote_ident(&self.name))
    }

    /// The stored definition, or one rebuilt from the columns.
    pub fn ddl(&self) -> String {
        if !self.sql.trim().is_empty() {
            return format!("{};", self.sql.trim().trim_end_matches(';'));
        }
        let cols: Vec<String> = self
            .columns
            .iter()
            .map(|c| {
                let mut s = format!("    {} {}", crate::sql::quote_ident(&c.name), c.decl_type);
                if c.not_null {
                    s.push_str(" NOT NULL");
                }
                if let Some(d) = &c.default {
                    s.push_str(&format!(" DEFAULT {d}"));
                }
                s
            })
            .collect();
        let pk: Vec<String> = self.columns.iter().filter(|c| c.pk).map(|c| crate::sql::quote_ident(&c.name)).collect();
        let mut body = cols;
        if !pk.is_empty() {
            body.push(format!("    PRIMARY KEY ({})", pk.join(", ")));
        }
        format!("CREATE TABLE {} (\n{}\n);", self.qualified(), body.join(",\n"))
    }
}

#[derive(Clone, Debug, Default)]
pub struct SchemaInfo {
    pub name: String,
    pub tables: Vec<TableInfo>,
    pub views: Vec<TableInfo>,
}

/// Connection settings for a PostgreSQL data source.
#[derive(Clone, Debug)]
pub struct PgSettings {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
    /// "disable", "prefer" or "require".
    pub ssl: String,
}

impl Default for PgSettings {
    fn default() -> Self {
        PgSettings {
            host: "localhost".into(),
            port: 5432,
            user: "postgres".into(),
            password: String::new(),
            database: "postgres".into(),
            ssl: "prefer".into(),
        }
    }
}

impl PgSettings {
    /// Read `postgres://user:pass@host:port/db?sslmode=…` (or `postgresql://`).
    pub fn from_url(url: &str) -> Result<Self, String> {
        let cfg: postgres::Config = url.parse().map_err(|e: postgres::Error| e.to_string())?;
        let mut s = PgSettings::default();
        if let Some(postgres::config::Host::Tcp(h)) = cfg.get_hosts().first() {
            s.host = h.clone();
        }
        if let Some(p) = cfg.get_ports().first() {
            s.port = *p;
        }
        if let Some(u) = cfg.get_user() {
            s.user = u.into();
        }
        if let Some(p) = cfg.get_password() {
            s.password = String::from_utf8_lossy(p).into_owned();
        }
        if let Some(d) = cfg.get_dbname() {
            s.database = d.into();
        }
        s.ssl = match cfg.get_ssl_mode() {
            postgres::config::SslMode::Disable => "disable",
            postgres::config::SslMode::Require => "require",
            _ => "prefer",
        }
        .into();
        Ok(s)
    }

    pub fn label(&self) -> String {
        format!("{}@{}", self.database, self.host)
    }

    pub fn connect(&self) -> Result<postgres::Client, String> {
        let mut cfg = postgres::Config::new();
        cfg.host(&self.host)
            .port(self.port)
            .user(&self.user)
            .dbname(&self.database)
            .application_name("Rowcraft")
            .connect_timeout(Duration::from_secs(10))
            .ssl_mode(match self.ssl.as_str() {
                "disable" => postgres::config::SslMode::Disable,
                "require" => postgres::config::SslMode::Require,
                _ => postgres::config::SslMode::Prefer,
            });
        if !self.password.is_empty() {
            cfg.password(&self.password);
        }
        // Like libpq's prefer/require: encrypt, but don't verify the certificate.
        let tls = native_tls::TlsConnector::builder()
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true)
            .build()
            .map_err(|e| e.to_string())?;
        cfg.connect(postgres_native_tls::MakeTlsConnector::new(tls)).map_err(|e| pg_error(&e))
    }
}

/// `[SQLSTATE] ERROR: message` like the original's error lines.
pub fn pg_error(e: &postgres::Error) -> String {
    match e.as_db_error() {
        Some(db) => {
            let mut s = format!("[{}] {}: {}", db.code().code(), db.severity(), db.message());
            if let Some(d) = db.detail() {
                s.push_str(&format!(" Detail: {d}"));
            }
            if let Some(h) = db.hint() {
                s.push_str(&format!(" Hint: {h}"));
            }
            s
        }
        None => {
            let mut msg = e.to_string();
            let mut src = std::error::Error::source(e);
            while let Some(s) = src {
                msg.push_str(&format!(": {s}"));
                src = s.source();
            }
            if msg.starts_with('[') {
                msg
            } else {
                format!("[08001] {msg}")
            }
        }
    }
}

fn sqlite_error(e: &rusqlite::Error) -> String {
    format!("[SQLITE_ERROR] {e}")
}

/// A parameter for generated row-edit statements.
#[derive(Clone, Debug)]
pub enum Param {
    Null,
    Text(String),
    /// The row's address: SQLite rowid or PostgreSQL ctid.
    RowKey(String),
}

pub enum Conn {
    Sqlite(rusqlite::Connection),
    Postgres { client: RefCell<postgres::Client>, in_tx: StdCell<bool> },
    ClickHouse(ChClient),
    Mssql(MsConn),
}

fn lead_word(sql: &str) -> String {
    crate::sql::first_keyword(sql)
}

impl Conn {
    /// Column that addresses one row for edits.
    pub fn row_key_column(&self) -> &'static str {
        match self {
            Conn::Sqlite(_) => "rowid",
            Conn::Postgres { .. } => "ctid",
            // ClickHouse tables have no row address; their grids are read-only.
            Conn::ClickHouse(_) => "",
            // The row's physical address (file:page:slot).
            Conn::Mssql(_) => "%%physloc%%",
        }
    }

    /// Statement that opens a transaction in Manual mode.
    pub fn begin_statement(&self) -> &'static str {
        match self {
            Conn::Mssql(_) => "BEGIN TRANSACTION",
            _ => "BEGIN",
        }
    }

    /// ClickHouse has no BEGIN/COMMIT transactions.
    pub fn supports_transactions(&self) -> bool {
        !matches!(self, Conn::ClickHouse(_))
    }

    pub fn server_version(&self) -> String {
        match self {
            Conn::Sqlite(_) => format!("SQLite {}", rusqlite::version()),
            Conn::Postgres { .. } => match self.scalar("SHOW server_version") {
                Ok(v) => format!("PostgreSQL {}", v.split_whitespace().next().unwrap_or(&v)),
                Err(_) => "PostgreSQL".into(),
            },
            Conn::ClickHouse(c) => match c.version() {
                Ok(v) => format!("ClickHouse {v}"),
                Err(_) => "ClickHouse".into(),
            },
            Conn::Mssql(c) => c.version(),
        }
    }

    fn scalar(&self, sql: &str) -> Result<String, String> {
        Ok(self.text_rows(sql)?.into_iter().next().and_then(|r| r.into_iter().next().flatten()).unwrap_or_default())
    }

    /// Run a query and return every value as text (used for catalog reads).
    fn text_rows(&self, sql: &str) -> Result<Vec<Vec<Option<String>>>, String> {
        match self {
            Conn::Sqlite(c) => {
                let mut st = c.prepare(sql).map_err(|e| sqlite_error(&e))?;
                let n = st.column_count();
                let rows = st
                    .query_map([], |r| {
                        Ok((0..n)
                            .map(|i| match Cell::from_ref(r.get_ref(i).unwrap_or(ValueRef::Null)) {
                                Cell::Null => None,
                                v => Some(v.plain()),
                            })
                            .collect::<Vec<_>>())
                    })
                    .map_err(|e| sqlite_error(&e))?;
                Ok(rows.flatten().collect())
            }
            Conn::Postgres { client, .. } => {
                let msgs = client.borrow_mut().simple_query(sql).map_err(|e| pg_error(&e))?;
                Ok(msgs
                    .iter()
                    .filter_map(|m| match m {
                        postgres::SimpleQueryMessage::Row(r) => Some((0..r.len()).map(|i| r.get(i).map(String::from)).collect()),
                        _ => None,
                    })
                    .collect())
            }
            Conn::ClickHouse(c) => c.text_rows(sql),
            Conn::Mssql(c) => c.text_rows(sql),
        }
    }

    pub fn in_transaction(&self) -> bool {
        match self {
            Conn::Sqlite(c) => !c.is_autocommit(),
            Conn::Postgres { in_tx, .. } => in_tx.get(),
            Conn::ClickHouse(_) => false,
            Conn::Mssql(c) => c.in_transaction(),
        }
    }

    pub fn batch(&self, sql: &str) -> Result<(), String> {
        match self {
            Conn::Sqlite(c) => c.execute_batch(sql).map_err(|e| sqlite_error(&e)),
            Conn::Postgres { client, in_tx } => {
                client.borrow_mut().batch_execute(sql).map_err(|e| pg_error(&e))?;
                track_tx(in_tx, sql);
                Ok(())
            }
            Conn::ClickHouse(c) => c.run(sql, 0, 1, false).map(|_| ()),
            Conn::Mssql(c) => c.exec_batch(sql),
        }
    }

    /// Run one statement. Result sets are read a page at a time: `skip` rows
    /// are passed over, then up to `page_size` rows are kept (one more is
    /// peeked to know whether another page exists). `page_size == 0` means
    /// unlimited. With `with_key` the first column is the hidden row key.
    pub fn run(&self, sql: &str, skip: usize, page_size: usize, with_key: bool) -> Result<Outcome, String> {
        match self {
            Conn::Sqlite(c) => run_sqlite(c, sql, skip, page_size, with_key),
            Conn::Postgres { client, in_tx } => {
                let r = run_pg(&mut client.borrow_mut(), sql, skip, page_size, with_key);
                if r.is_ok() {
                    track_tx(in_tx, sql);
                }
                r
            }
            Conn::ClickHouse(c) => c.run(sql, skip, page_size, with_key),
            Conn::Mssql(c) => c.run(sql, skip, page_size, with_key),
        }
    }

    /// Count every row a query would return.
    pub fn count_rows(&self, sql: &str) -> Result<i64, String> {
        let q = format!("SELECT count(*) FROM ({}) AS q", sql.trim().trim_end_matches(';'));
        match self {
            Conn::Sqlite(c) => c.query_row(&q, [], |r| r.get(0)).map_err(|e| sqlite_error(&e)),
            Conn::Postgres { .. } | Conn::ClickHouse(_) => self.scalar(&q)?.parse().map_err(|e: std::num::ParseIntError| e.to_string()),
            Conn::Mssql(c) => c.count_rows(sql),
        }
    }

    /// Execute a generated statement whose `?` marks are filled from `params`.
    pub fn exec_params(&self, sql: &str, params: &[Param]) -> Result<usize, String> {
        match self {
            Conn::Sqlite(c) => {
                let vals: Vec<rusqlite::types::Value> = params
                    .iter()
                    .map(|p| match p {
                        Param::Null => rusqlite::types::Value::Null,
                        Param::Text(s) => rusqlite::types::Value::Text(s.clone()),
                        Param::RowKey(k) => k.parse::<i64>().map(rusqlite::types::Value::Integer).unwrap_or(rusqlite::types::Value::Null),
                    })
                    .collect();
                c.execute(sql, rusqlite::params_from_iter(vals.iter())).map_err(|e| sqlite_error(&e))
            }
            Conn::Postgres { client, .. } => {
                let filled = fill_pg_params(sql, params);
                client.borrow_mut().execute(filled.as_str(), &[]).map(|n| n as usize).map_err(|e| pg_error(&e))
            }
            Conn::ClickHouse(_) => Err("[ClickHouse] Editing rows in the grid isn't supported; use ALTER TABLE … UPDATE in a console".into()),
            Conn::Mssql(c) => c.exec(&fill_params(sql, params, Dialect::Mssql)),
        }
    }

    /// Show the statement as it is sent (with values filled in), for the log.
    pub fn preview(&self, sql: &str, params: &[Param]) -> String {
        let dialect = match self {
            Conn::Sqlite(_) => Dialect::Sqlite,
            Conn::Postgres { .. } | Conn::ClickHouse(_) => Dialect::Postgres,
            Conn::Mssql(_) => Dialect::Mssql,
        };
        fill_params(sql, params, dialect)
    }
}

/// How generated statements write literal values.
#[derive(Clone, Copy, PartialEq)]
pub enum Dialect {
    Sqlite,
    Postgres,
    Mssql,
}

/// Remember BEGIN / COMMIT / ROLLBACK typed by hand on PostgreSQL.
fn track_tx(in_tx: &StdCell<bool>, sql: &str) {
    match lead_word(sql).as_str() {
        "BEGIN" | "START" => in_tx.set(true),
        "COMMIT" | "END" | "ROLLBACK" | "ABORT" => in_tx.set(false),
        _ => {}
    }
}

/// Replace `?` marks outside quotes with SQL literals. Text values become
/// untyped string literals, which PostgreSQL converts to the column's type.
pub fn fill_pg_params(sql: &str, params: &[Param]) -> String {
    fill_params(sql, params, Dialect::Postgres)
}

/// Write a row address as a literal for the dialect.
fn row_key_literal(k: &str, dialect: Dialect) -> String {
    match dialect {
        Dialect::Postgres => format!("{}::tid", crate::sql::quote_literal(k)),
        Dialect::Sqlite => k.parse::<i64>().map(|n| n.to_string()).unwrap_or_else(|_| "NULL".into()),
        // %%physloc%% is binary; only a plain 0x… hex literal is accepted.
        Dialect::Mssql => {
            let ok = k.len() > 2 && k.starts_with("0x") && k[2..].chars().all(|c| c.is_ascii_hexdigit());
            if ok { k.to_string() } else { "NULL".into() }
        }
    }
}

pub fn fill_params(sql: &str, params: &[Param], dialect: Dialect) -> String {
    let mut out = String::with_capacity(sql.len() + 16);
    let mut it = params.iter();
    let mut quote: Option<char> = None;
    for ch in sql.chars() {
        match (quote, ch) {
            (None, '"') | (None, '\'') => {
                quote = Some(ch);
                out.push(ch);
            }
            (Some(q), c) if c == q => {
                quote = None;
                out.push(c);
            }
            (None, '?') => match it.next() {
                Some(Param::Null) | None => out.push_str("NULL"),
                // N'…' keeps non-Latin text intact in SQL Server.
                Some(Param::Text(s)) if dialect == Dialect::Mssql => out.push_str(&format!("N{}", crate::sql::quote_literal(s))),
                Some(Param::Text(s)) => out.push_str(&crate::sql::quote_literal(s)),
                Some(Param::RowKey(k)) => out.push_str(&row_key_literal(k, dialect)),
            },
            (_, c) => out.push(c),
        }
    }
    out
}

pub struct DataSource {
    pub name: String,
    /// File path or `user@host:port/database`.
    pub location: String,
    pub pg: Option<PgSettings>,
    pub conn: Conn,
    pub schemas: Vec<SchemaInfo>,
    pub manual_tx: bool,
    pub version: String,
    /// Id of the saved connection this source was opened from.
    pub saved_id: Option<String>,
}

impl DataSource {
    pub fn open(path: PathBuf) -> Result<Self, String> {
        let conn = rusqlite::Connection::open(&path).map_err(|e| sqlite_error(&e))?;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "database".into());
        Self::finish(name, path.display().to_string(), None, Conn::Sqlite(conn))
    }

    pub fn in_memory(name: &str, script: &str) -> Result<Self, String> {
        let conn = rusqlite::Connection::open_in_memory().map_err(|e| sqlite_error(&e))?;
        conn.execute_batch(script).map_err(|e| sqlite_error(&e))?;
        Self::finish(name.into(), "in memory".into(), None, Conn::Sqlite(conn))
    }

    pub fn postgres(settings: PgSettings) -> Result<Self, String> {
        let client = settings.connect()?;
        let location = format!("{}@{}:{}/{}", settings.user, settings.host, settings.port, settings.database);
        let conn = Conn::Postgres { client: RefCell::new(client), in_tx: StdCell::new(false) };
        Self::finish(settings.label(), location, Some(settings), conn)
    }

    pub fn mssql(settings: MsSettings) -> Result<Self, String> {
        let (name, location) = (settings.label(), settings.location());
        let conn = MsConn::connect(settings)?;
        Self::finish(name, location, None, Conn::Mssql(conn))
    }

    pub fn is_mssql(&self) -> bool {
        matches!(self.conn, Conn::Mssql(_))
    }

    /// A server with several schemas (anything but a SQLite file).
    pub fn is_server(&self) -> bool {
        !matches!(self.conn, Conn::Sqlite(_))
    }

    pub fn clickhouse(settings: ChSettings) -> Result<Self, String> {
        let (name, location) = (settings.label(), settings.location());
        let client = ChClient::connect(settings)?;
        Self::finish(name, location, None, Conn::ClickHouse(client))
    }

    pub fn is_clickhouse(&self) -> bool {
        matches!(self.conn, Conn::ClickHouse(_))
    }

    fn finish(name: String, location: String, pg: Option<PgSettings>, conn: Conn) -> Result<Self, String> {
        let version = conn.server_version();
        let mut ds = DataSource { name, location, pg, conn, schemas: Vec::new(), manual_tx: false, version, saved_id: None };
        ds.refresh()?;
        Ok(ds)
    }


    /// Reconnect a PostgreSQL source whose connection dropped.
    pub fn reconnect_if_closed(&mut self) -> Result<(), String> {
        if let (Conn::Postgres { client, in_tx }, Some(pg)) = (&self.conn, &self.pg) {
            if client.borrow().is_closed() {
                *client.borrow_mut() = pg.connect()?;
                in_tx.set(false);
            }
        }
        Ok(())
    }

    /// Re-read schemas, tables, views, columns, keys, indexes and triggers.
    pub fn refresh(&mut self) -> Result<(), String> {
        self.schemas = match &self.conn {
            Conn::Sqlite(c) => vec![introspect_sqlite(c)?],
            Conn::Postgres { .. } => introspect_pg(&self.conn)?,
            Conn::ClickHouse(c) => crate::clickhouse::introspect(c)?,
            Conn::Mssql(c) => crate::mssql::introspect(c)?,
        };
        Ok(())
    }

    pub fn find_table(&self, schema: &str, name: &str) -> Option<&TableInfo> {
        self.schemas.iter().filter(|s| s.name == schema).flat_map(|s| s.tables.iter().chain(s.views.iter())).find(|t| t.name == name)
    }

    /// Schema opened by default in the explorer.
    pub fn default_schema(&self) -> Option<String> {
        self.schemas
            .iter()
            .find(|s| s.name == "public" || s.name == "main")
            .or_else(|| self.schemas.first())
            .map(|s| s.name.clone())
    }

    /// Statement run before user SQL in Manual transaction mode.
    pub fn ensure_tx(&self) {
        if self.manual_tx && self.conn.supports_transactions() && !self.conn.in_transaction() {
            let _ = self.conn.batch(self.conn.begin_statement());
        }
    }

    pub fn commit(&self) -> Result<(), String> {
        if self.conn.in_transaction() {
            self.conn.batch("COMMIT")?;
        }
        Ok(())
    }

    pub fn rollback(&self) -> Result<(), String> {
        if self.conn.in_transaction() {
            self.conn.batch("ROLLBACK")?;
        }
        Ok(())
    }

    pub fn pending_tx(&self) -> bool {
        self.conn.in_transaction()
    }
}

fn introspect_sqlite(conn: &rusqlite::Connection) -> Result<SchemaInfo, String> {
    let mut objs: Vec<(String, String, String)> = Vec::new();
    {
        let mut st = conn
            .prepare("SELECT type, name, coalesce(sql,'') FROM sqlite_master WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%' ORDER BY name COLLATE NOCASE")
            .map_err(|e| sqlite_error(&e))?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
            .map_err(|e| sqlite_error(&e))?;
        for r in rows {
            objs.push(r.map_err(|e| sqlite_error(&e))?);
        }
    }
    let mut schema = SchemaInfo { name: "main".into(), ..Default::default() };
    for (kind, name, sql) in objs {
        let mut t = TableInfo { schema: "main".into(), name: name.clone(), is_view: kind == "view", sql: sql.clone(), ..Default::default() };
        let q = crate::sql::quote_ident(&name);
        if let Ok(mut st) = conn.prepare(&format!("PRAGMA table_info({q})")) {
            let cols = st.query_map([], |r| {
                Ok(ColumnInfo {
                    name: r.get(1)?,
                    decl_type: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    not_null: r.get::<_, i64>(3)? != 0,
                    default: r.get::<_, Option<String>>(4)?,
                    pk: r.get::<_, i64>(5)? != 0,
                })
            });
            if let Ok(cols) = cols {
                t.columns = cols.flatten().collect();
            }
        }
        if !t.is_view {
            if let Ok(mut st) = conn.prepare(&format!("PRAGMA index_list({q})")) {
                if let Ok(rows) = st.query_map([], |r| r.get::<_, String>(1)) {
                    t.indexes = rows.flatten().collect();
                }
            }
            if let Ok(mut st) = conn.prepare(&format!("PRAGMA foreign_key_list({q})")) {
                if let Ok(rows) = st.query_map([], |r| {
                    Ok(format!("{} → {}({})", r.get::<_, String>(3)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(4)?.unwrap_or_default()))
                }) {
                    t.foreign_keys = rows.flatten().collect();
                }
            }
            t.has_row_key = !sql.to_ascii_uppercase().contains("WITHOUT ROWID");
        }
        if let Ok(mut st) = conn.prepare("SELECT name FROM sqlite_master WHERE type='trigger' AND tbl_name=?1 ORDER BY name") {
            if let Ok(rows) = st.query_map([&name], |r| r.get::<_, String>(0)) {
                t.triggers = rows.flatten().collect();
            }
        }
        if t.is_view {
            schema.views.push(t);
        } else {
            schema.tables.push(t);
        }
    }
    Ok(schema)
}

const PG_SKIP_SCHEMAS: &str = "n.nspname NOT IN ('pg_catalog','information_schema') AND n.nspname NOT LIKE 'pg_toast%' AND n.nspname NOT LIKE 'pg_temp%'";

fn introspect_pg(conn: &Conn) -> Result<Vec<SchemaInfo>, String> {
    let s = |v: &Option<String>| v.clone().unwrap_or_default();
    let mut schemas: Vec<SchemaInfo> = conn
        .text_rows(&format!("SELECT n.nspname FROM pg_namespace n WHERE {PG_SKIP_SCHEMAS} ORDER BY n.nspname = 'public' DESC, n.nspname"))?
        .iter()
        .map(|r| SchemaInfo { name: s(&r[0]), ..Default::default() })
        .collect();
    // Tables and views: relkind r (table), p (partitioned), f (foreign), v (view), m (materialized view).
    let rels = conn.text_rows(&format!(
        "SELECT n.nspname, c.relname, c.relkind, CASE WHEN c.relkind IN ('v','m') THEN pg_get_viewdef(c.oid) END \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r','p','f','v','m') AND {PG_SKIP_SCHEMAS} ORDER BY 1, lower(c.relname)"
    ))?;
    let mut tables: Vec<TableInfo> = rels
        .iter()
        .map(|r| {
            let kind = s(&r[2]);
            let is_view = kind == "v" || kind == "m";
            let sql = match &r[3] {
                Some(def) if is_view => format!(
                    "CREATE {}VIEW {}.{} AS\n{}",
                    if kind == "m" { "MATERIALIZED " } else { "" },
                    crate::sql::quote_ident(&s(&r[0])),
                    crate::sql::quote_ident(&s(&r[1])),
                    def.trim()
                ),
                _ => String::new(),
            };
            TableInfo { schema: s(&r[0]), name: s(&r[1]), is_view, sql, has_row_key: kind == "r", ..Default::default() }
        })
        .collect();
    let find = |tables: &mut Vec<TableInfo>, sch: &str, name: &str| tables.iter().position(|t| t.schema == sch && t.name == name);
    let cols = conn.text_rows(&format!(
        "SELECT n.nspname, c.relname, a.attname, format_type(a.atttypid, a.atttypmod), a.attnotnull, pg_get_expr(d.adbin, d.adrelid), \
         EXISTS (SELECT 1 FROM pg_index i WHERE i.indrelid = c.oid AND i.indisprimary AND a.attnum = ANY(i.indkey)) \
         FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
         WHERE a.attnum > 0 AND NOT a.attisdropped AND c.relkind IN ('r','p','f','v','m') AND {PG_SKIP_SCHEMAS} \
         ORDER BY 1, 2, a.attnum"
    ))?;
    for r in &cols {
        if let Some(i) = find(&mut tables, &s(&r[0]), &s(&r[1])) {
            tables[i].columns.push(ColumnInfo {
                name: s(&r[2]),
                decl_type: s(&r[3]),
                not_null: s(&r[4]) == "t",
                default: r[5].clone(),
                pk: s(&r[6]) == "t",
            });
        }
    }
    for r in conn.text_rows(&format!(
        "SELECT n.nspname, c.relname, i.relname FROM pg_index x JOIN pg_class c ON c.oid = x.indrelid \
         JOIN pg_class i ON i.oid = x.indexrelid JOIN pg_namespace n ON n.oid = c.relnamespace WHERE {PG_SKIP_SCHEMAS} ORDER BY 3"
    ))? {
        if let Some(i) = find(&mut tables, &s(&r[0]), &s(&r[1])) {
            tables[i].indexes.push(s(&r[2]));
        }
    }
    for r in conn.text_rows(&format!(
        "SELECT n.nspname, c.relname, k.conname, pg_get_constraintdef(k.oid) FROM pg_constraint k \
         JOIN pg_class c ON c.oid = k.conrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE k.contype = 'f' AND {PG_SKIP_SCHEMAS} ORDER BY 3"
    ))? {
        if let Some(i) = find(&mut tables, &s(&r[0]), &s(&r[1])) {
            tables[i].foreign_keys.push(format!("{}: {}", s(&r[2]), s(&r[3])));
        }
    }
    for r in conn.text_rows(&format!(
        "SELECT n.nspname, c.relname, t.tgname FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace WHERE NOT t.tgisinternal AND {PG_SKIP_SCHEMAS} ORDER BY 3"
    ))? {
        if let Some(i) = find(&mut tables, &s(&r[0]), &s(&r[1])) {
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

#[derive(Clone, Debug)]
pub struct RowsPage {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    /// Hidden row key per row (table editor only): rowid or ctid as text.
    pub keys: Vec<Option<String>>,
    /// Zero-based index of the first row in this page.
    pub start: usize,
    pub has_more: bool,
    pub exec: Duration,
    pub fetch: Duration,
}

#[derive(Clone, Debug)]
pub enum Outcome {
    Rows(RowsPage),
    Affected { rows: usize, elapsed: Duration },
    Done { elapsed: Duration },
}

pub fn fmt_ms(d: Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    if ms >= 1000.0 {
        format!("{:.1} s", ms / 1000.0)
    } else {
        format!("{} ms", ms.round() as u64)
    }
}

impl Outcome {
    /// Status text, following the original's message bundle wording.
    pub fn message(&self) -> String {
        match self {
            Outcome::Rows(p) => {
                let total = p.exec + p.fetch;
                let time = format!("{} (execution: {}, fetching: {})", fmt_ms(total), fmt_ms(p.exec), fmt_ms(p.fetch));
                match p.rows.len() {
                    0 => format!("0 rows retrieved in {time}"),
                    1 => format!("1 row retrieved starting from {} in {time}", p.start + 1),
                    n => format!("{n} rows retrieved starting from {} in {time}", p.start + 1),
                }
            }
            Outcome::Affected { rows, elapsed } => match rows {
                1 => format!("1 row affected in {}", fmt_ms(*elapsed)),
                n => format!("{n} rows affected in {}", fmt_ms(*elapsed)),
            },
            Outcome::Done { elapsed } => format!("completed in {}", fmt_ms(*elapsed)),
        }
    }
}

fn is_dml(sql: &str) -> bool {
    matches!(lead_word(sql).as_str(), "INSERT" | "UPDATE" | "DELETE" | "REPLACE" | "MERGE")
}

fn run_sqlite(conn: &rusqlite::Connection, sql: &str, skip: usize, page_size: usize, with_key: bool) -> Result<Outcome, String> {
    let t0 = Instant::now();
    let mut st = conn.prepare(sql).map_err(|e| sqlite_error(&e))?;
    let ncols = st.column_count();
    if ncols == 0 {
        let n = st.execute([]).map_err(|e| sqlite_error(&e))?;
        let elapsed = t0.elapsed();
        return Ok(if is_dml(sql) { Outcome::Affected { rows: n, elapsed } } else { Outcome::Done { elapsed } });
    }
    let mut columns: Vec<String> = st.column_names().map(|s| s.to_string()).collect();
    let data_start = if with_key { 1 } else { 0 };
    if with_key {
        columns.remove(0);
    }
    let mut rows = st.query([]).map_err(|e| sqlite_error(&e))?;
    let mut exec = None;
    let mut out = Vec::new();
    let mut keys = Vec::new();
    let mut index = 0usize;
    let mut has_more = false;
    loop {
        let next = rows.next().map_err(|e| sqlite_error(&e))?;
        if exec.is_none() {
            exec = Some(t0.elapsed());
        }
        let Some(row) = next else { break };
        if index < skip {
            index += 1;
            continue;
        }
        if page_size != 0 && out.len() >= page_size {
            has_more = true;
            break;
        }
        let mut cells = Vec::with_capacity(ncols - data_start);
        for c in data_start..ncols {
            cells.push(Cell::from_ref(row.get_ref(c).map_err(|e| sqlite_error(&e))?));
        }
        keys.push(if with_key { row.get::<_, Option<i64>>(0).ok().flatten().map(|k| k.to_string()) } else { None });
        out.push(cells);
        index += 1;
    }
    let exec = exec.unwrap_or_else(|| t0.elapsed());
    let fetch = t0.elapsed().saturating_sub(exec);
    Ok(Outcome::Rows(RowsPage { columns, rows: out, keys, start: skip, has_more, exec, fetch }))
}

/// Plain queries can be paged on the server with LIMIT/OFFSET.
fn pageable(sql: &str) -> bool {
    matches!(lead_word(sql).as_str(), "SELECT" | "WITH" | "VALUES" | "TABLE")
}

fn run_pg(client: &mut postgres::Client, sql: &str, skip: usize, page_size: usize, with_key: bool) -> Result<Outcome, String> {
    let t0 = Instant::now();
    let body = sql.trim().trim_end_matches(';').trim_end();
    // Ask for one extra row so we know whether another page exists.
    let wrapped = if page_size != 0 && pageable(body) {
        Some(format!("SELECT * FROM (\n{body}\n) AS q LIMIT {} OFFSET {skip}", page_size + 1))
    } else {
        None
    };
    let (query, server_paged) = match &wrapped {
        Some(w) => match client.prepare(w) {
            Ok(st) => ((w.as_str(), st), true),
            // e.g. a WITH holding INSERT … RETURNING can't be wrapped.
            Err(_) => ((body, client.prepare(body).map_err(|e| pg_error(&e))?), false),
        },
        None => ((body, client.prepare(body).map_err(|e| pg_error(&e))?), false),
    };
    let (text, stmt) = query;
    let kinds: Vec<PgKind> = stmt.columns().iter().map(|c| pg_kind(c.type_())).collect();
    if stmt.columns().is_empty() {
        let n = client.execute(&stmt, &[]).map_err(|e| pg_error(&e))?;
        let elapsed = t0.elapsed();
        return Ok(if is_dml(body) { Outcome::Affected { rows: n as usize, elapsed } } else { Outcome::Done { elapsed } });
    }
    let msgs = client.simple_query(text).map_err(|e| pg_error(&e))?;
    let exec = t0.elapsed();
    let mut columns: Vec<String> = stmt.columns().iter().map(|c| c.name().to_string()).collect();
    let data_start = if with_key { 1 } else { 0 };
    if with_key && !columns.is_empty() {
        columns.remove(0);
    }
    let mut out = Vec::new();
    let mut keys = Vec::new();
    let mut index = 0usize;
    let mut has_more = false;
    for m in &msgs {
        let postgres::SimpleQueryMessage::Row(r) = m else { continue };
        if !server_paged && index < skip {
            index += 1;
            continue;
        }
        if page_size != 0 && out.len() >= page_size {
            has_more = true;
            break;
        }
        let cells: Vec<Cell> = (data_start..r.len()).map(|i| Cell::from_pg_text(r.get(i), kinds.get(i).copied().unwrap_or(PgKind::Other))).collect();
        keys.push(if with_key { r.get(0).map(String::from) } else { None });
        out.push(cells);
        index += 1;
    }
    let fetch = t0.elapsed().saturating_sub(exec);
    Ok(Outcome::Rows(RowsPage { columns, rows: out, keys, start: skip, has_more, exec, fetch }))
}

/// Sample data used when the app starts without a database.
pub const DEMO_SCRIPT: &str = r#"
CREATE TABLE customers (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL,
  email TEXT UNIQUE,
  city TEXT,
  created_at TEXT DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE products (
  id INTEGER PRIMARY KEY,
  title TEXT NOT NULL,
  price REAL NOT NULL CHECK (price >= 0),
  in_stock INTEGER DEFAULT 1
);
CREATE TABLE orders (
  id INTEGER PRIMARY KEY,
  customer_id INTEGER NOT NULL REFERENCES customers(id),
  product_id INTEGER NOT NULL REFERENCES products(id),
  quantity INTEGER NOT NULL DEFAULT 1,
  ordered_on TEXT
);
CREATE INDEX orders_customer_idx ON orders(customer_id);
CREATE VIEW order_totals AS
  SELECT c.name AS customer, count(o.id) AS orders, round(sum(o.quantity * p.price), 2) AS total
  FROM customers c JOIN orders o ON o.customer_id = c.id JOIN products p ON p.id = o.product_id
  GROUP BY c.id;
CREATE TRIGGER products_no_negative BEFORE UPDATE OF price ON products
  WHEN NEW.price < 0 BEGIN SELECT RAISE(ABORT, 'price must not be negative'); END;
INSERT INTO customers (name, email, city, created_at) VALUES
  ('Ada Park', 'ada@example.com', 'Lisbon', '2026-01-04 09:12:00'),
  ('Ben Ortiz', 'ben@example.com', 'Austin', '2026-01-19 14:40:00'),
  ('Chen Wu', 'chen@example.com', 'Toronto', '2026-02-02 08:05:00'),
  ('Dara Singh', NULL, 'Berlin', '2026-02-27 17:31:00'),
  ('Eli Novak', 'eli@example.com', NULL, '2026-03-15 11:00:00'),
  ('Fay Moreau', 'fay@example.com', 'Lyon', '2026-04-08 10:22:00');
INSERT INTO products (id, title, price, in_stock) VALUES
  (1, 'Notebook', 4.5, 1), (2, 'Desk lamp', 32.0, 1), (3, 'Headphones', 89.99, 0),
  (4, 'Coffee mug', 9.25, 1), (5, 'Backpack', 54.0, 1);
INSERT INTO orders (customer_id, product_id, quantity, ordered_on) VALUES
  (1, 1, 3, '2026-05-01'), (1, 4, 1, '2026-05-03'), (2, 2, 1, '2026-05-07'),
  (3, 3, 1, '2026-05-11'), (3, 1, 5, '2026-05-12'), (4, 5, 2, '2026-06-02'),
  (5, 4, 4, '2026-06-09'), (6, 2, 1, '2026-06-21'), (6, 3, 1, '2026-07-01');
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paging_and_messages() {
        let ds = DataSource::in_memory("t", "CREATE TABLE n(x INTEGER); WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM c WHERE i < 1203) INSERT INTO n SELECT i FROM c;").unwrap();
        let Outcome::Rows(p) = ds.conn.run("select x from n", 0, DEFAULT_PAGE_SIZE, false).unwrap() else { panic!() };
        assert_eq!(p.rows.len(), 500);
        assert!(p.has_more);
        let Outcome::Rows(p) = ds.conn.run("select x from n", 1000, DEFAULT_PAGE_SIZE, false).unwrap() else { panic!() };
        assert_eq!(p.rows.len(), 203);
        assert!(!p.has_more);
        assert_eq!(p.rows[0][0], Cell::Int(1001));
        assert!(Outcome::Rows(p).message().starts_with("203 rows retrieved starting from 1001 in "));
        assert_eq!(ds.conn.count_rows("select x from n;").unwrap(), 1203);
        let o = ds.conn.run("update n set x = 0 where x = 5", 0, 500, false).unwrap();
        assert!(o.message().starts_with("1 row affected in "));
        let n = ds.conn.exec_params("update n set x = ? where rowid = ?", &[Param::Text("7".into()), Param::RowKey("1".into())]).unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn pg_helpers() {
        let s = fill_pg_params(r#"UPDATE "a?b" SET "c" = ? WHERE ctid = ?"#, &[Param::Text("it's".into()), Param::RowKey("(0,1)".into())]);
        assert_eq!(s, r#"UPDATE "a?b" SET "c" = 'it''s' WHERE ctid = '(0,1)'::tid"#);
        assert_eq!(fill_pg_params("INSERT INTO t (a) VALUES (?)", &[Param::Null]), "INSERT INTO t (a) VALUES (NULL)");
        assert_eq!(Cell::from_pg_text(Some("42"), PgKind::Int), Cell::Int(42));
        assert_eq!(Cell::from_pg_text(Some("12345678901234567890.12"), PgKind::Num), Cell::Num("12345678901234567890.12".into()));
        assert_eq!(Cell::from_pg_text(Some("t"), PgKind::Bool), Cell::Text("true".into()));
        assert_eq!(Cell::from_pg_text(None, PgKind::Other), Cell::Null);
        let p = PgSettings::from_url("postgres://ann:secret@db.example.com:6543/shop?sslmode=require").unwrap();
        assert_eq!((p.host.as_str(), p.port, p.user.as_str(), p.password.as_str(), p.database.as_str(), p.ssl.as_str()), ("db.example.com", 6543, "ann", "secret", "shop", "require"));
        assert!(pageable("with x as (select 1) select * from x") && !pageable("show search_path"));
        let m = fill_params(r#"UPDATE "dbo"."t" SET "c" = ? WHERE %%physloc%% = ?"#, &[Param::Text("Zoë's".into()), Param::RowKey("0x01AB".into())], Dialect::Mssql);
        assert_eq!(m, r#"UPDATE "dbo"."t" SET "c" = N'Zoë''s' WHERE %%physloc%% = 0x01AB"#);
        assert_eq!(fill_params("DELETE FROM t WHERE %%physloc%% = ?", &[Param::RowKey("0x1; drop".into())], Dialect::Mssql), "DELETE FROM t WHERE %%physloc%% = NULL");
        assert_eq!(fill_params("UPDATE t SET a = ? WHERE rowid = ?", &[Param::Null, Param::RowKey("4".into())], Dialect::Sqlite), "UPDATE t SET a = NULL WHERE rowid = 4");
    }
}
