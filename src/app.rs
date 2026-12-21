//! Main window: Database Explorer, editor tabs (query consoles and table data),
//! result/output panel, history and the data source dialog.

use crate::clickhouse::ChSettings;
use crate::complete;
use crate::mssql::MsSettings;
use crate::db::{self, DataSource, Outcome, Param, PgSettings};
use crate::grid::{Grid, GridAction, NULL_MARK};
use crate::sql;
use crate::store::{self, Kind, SavedConnection};
use crate::theme;
use crate::install;
use crate::update;
use egui::{Align, Align2, Color32, FontId, Key, KeyboardShortcut, Layout, Modifiers, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

static EXIT_CODE: AtomicU8 = AtomicU8::new(0);

pub fn exit_code() -> u8 {
    EXIT_CODE.load(Ordering::SeqCst)
}

const SCREENSHOT_FRAME: u64 = 120;

struct ResultTab {
    title: String,
    sql: String,
    source: usize,
    grid: Grid,
}

struct Console {
    title: String,
    source: usize,
    text: String,
    caret: usize,
    selection: Option<Range<usize>>,
    results: Vec<ResultTab>,
    /// None shows the Output log.
    shown_result: Option<usize>,
    /// The editor widget's id (known after it was first drawn).
    editor_id: Option<egui::Id>,
    /// Open code-completion list.
    popup: Option<CompletionPopup>,
}

struct CompletionPopup {
    comp: complete::Completion,
    selected: usize,
    /// Scroll the selected row into view on the next draw.
    scroll: bool,
    /// Where the list was drawn last frame (clicks there keep it open).
    rect: Option<Rect>,
}

struct TableTab {
    source: usize,
    schema: String,
    table: String,
    /// `"schema"."table"`.
    qualified: String,
    where_text: String,
    order_text: String,
    editable: bool,
    grid: Option<Grid>,
    error: Option<String>,
}

enum Tab {
    Console(Console),
    Table(TableTab),
}

impl Tab {
    fn title(&self) -> String {
        match self {
            Tab::Console(c) => c.title.clone(),
            Tab::Table(t) => t.table.clone(),
        }
    }
    fn source(&self) -> usize {
        match self {
            Tab::Console(c) => c.source,
            Tab::Table(t) => t.source,
        }
    }
    fn source_mut(&mut self) -> &mut usize {
        match self {
            Tab::Console(c) => &mut c.source,
            Tab::Table(t) => &mut t.source,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum LogKind {
    Query,
    Info,
    Error,
}

struct LogLine {
    kind: LogKind,
    text: String,
}

struct HistoryItem {
    when: String,
    source: String,
    sql: String,
}

enum Action {
    OpenTable(usize, String, String),
    NewConsole(usize),
    RefreshSource(usize),
    RemoveSource(usize),
    Copy(String),
    InsertIntoConsole(String),
    /// Saved connections, by id.
    ConnectSaved(String),
    EditSaved(String),
    ForgetSaved(String),
}

pub struct RowcraftApp {
    sources: Vec<DataSource>,
    tabs: Vec<Tab>,
    active: usize,
    expanded: HashSet<String>,
    tree_selected: Option<String>,
    output: Vec<LogLine>,
    history: Vec<HistoryItem>,
    status: String,
    console_counter: usize,
    // Data source dialog.
    show_add: bool,
    add_name: String,
    add_path: String,
    add_msg: Option<(bool, String)>,
    add_driver: Driver,
    add_pg: PgSettings,
    add_port: String,
    add_url: String,
    add_ch: ChSettings,
    add_ch_port: String,
    add_ms: MsSettings,
    add_ms_port: String,
    /// Remember the connection after OK.
    add_save: bool,
    /// Keep the password in the system keychain.
    add_save_password: bool,
    /// Saved connection being edited.
    add_editing: Option<String>,
    /// Connections saved between restarts (passwords live in the keychain).
    saved: Vec<SavedConnection>,
    show_history: bool,
    history_filter: String,
    // Update checking.
    update_rx: Option<Receiver<update::Outcome>>,
    /// A newer release, once one is known.
    update: Option<update::Release>,
    /// The running check was asked for, so its answer is shown even when there's nothing new.
    update_manual: bool,
    show_update: bool,
    update_msg: Option<String>,
    /// Download and preparation of an update in progress.
    install_job: Option<install::Job>,
    /// An update ready to install when Rowcraft quits.
    staged: Option<install::Staged>,
    /// Start the new version after quitting.
    relaunch: bool,
    // Screenshot mode.
    screenshot: Option<PathBuf>,
    frame: u64,
    shot_done: Arc<AtomicBool>,
}

#[derive(Clone, Copy, PartialEq)]
enum Driver {
    Sqlite,
    Postgres,
    ClickHouse,
    Mssql,
}

/// A data source named on the command line: a file, or a postgres://,
/// clickhouse://, sqlserver:// (mssql://, jdbc:sqlserver://) URL.
fn open_arg(arg: &str) -> Result<DataSource, String> {
    if arg.starts_with("postgres://") || arg.starts_with("postgresql://") {
        DataSource::postgres(PgSettings::from_url(arg)?)
    } else if arg.starts_with("clickhouse://") || arg.starts_with("ch://") {
        DataSource::clickhouse(ChSettings::from_url(arg)?)
    } else if arg.starts_with("sqlserver://") || arg.starts_with("mssql://") || arg.starts_with("jdbc:sqlserver://") {
        DataSource::mssql(MsSettings::from_url(arg)?)
    } else {
        DataSource::open(PathBuf::from(arg))
    }
}

fn now_stamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// `postgres://ann:secret@host/db` → `postgres://ann:***@host/db` for messages.
fn hide_password(s: &str) -> String {
    if let (Some(scheme), Some(at)) = (s.find("://"), s.rfind('@')) {
        let creds = &s[scheme + 3..at];
        if let Some(colon) = creds.find(':') {
            return format!("{}{}:***{}", &s[..scheme + 3], &creds[..colon], &s[at..]);
        }
    }
    s.to_string()
}

fn char_to_byte(text: &str, ci: usize) -> usize {
    text.char_indices().nth(ci).map(|(b, _)| b).unwrap_or(text.len())
}

/// Guess a result tab title from the statement ("orders" for SELECT … FROM orders).
fn result_title(sql: &str, n: usize) -> String {
    let words: Vec<&str> = sql.split_whitespace().collect();
    for (i, w) in words.iter().enumerate() {
        if w.eq_ignore_ascii_case("from") {
            if let Some(next) = words.get(i + 1) {
                let name = next.trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '.');
                if !name.is_empty() && !name.eq_ignore_ascii_case("select") {
                    return name.to_string();
                }
            }
        }
    }
    format!("Result {n}")
}

impl RowcraftApp {
    pub fn new(cc: &eframe::CreationContext<'_>, files: Vec<PathBuf>, screenshot: Option<PathBuf>) -> Self {
        theme::apply(&cc.egui_ctx);
        let mut app = RowcraftApp {
            sources: Vec::new(),
            tabs: Vec::new(),
            active: 0,
            expanded: HashSet::new(),
            tree_selected: None,
            output: Vec::new(),
            history: Vec::new(),
            status: String::new(),
            console_counter: 0,
            show_add: false,
            add_name: String::new(),
            add_path: String::new(),
            add_msg: None,
            add_driver: Driver::Sqlite,
            add_pg: PgSettings::default(),
            add_port: "5432".into(),
            add_ch: ChSettings::default(),
            add_ch_port: "8123".into(),
            add_ms: MsSettings::default(),
            add_ms_port: "1433".into(),
            add_url: String::new(),
            add_save: true,
            add_save_password: true,
            add_editing: None,
            saved: Vec::new(),
            show_history: false,
            history_filter: String::new(),
            update_rx: None,
            update: None,
            update_manual: false,
            show_update: false,
            update_msg: None,
            install_job: None,
            staged: None,
            relaunch: false,
            screenshot,
            frame: 0,
            shot_done: Arc::new(AtomicBool::new(false)),
        };
        let had_files = !files.is_empty();
        // Screenshots stay predictable and private: saved connections are only
        // shown when a settings folder is named explicitly.
        if app.screenshot.is_none() || std::env::var_os("ROWCRAFT_CONFIG_DIR").is_some() {
            match store::load() {
                Ok(list) => app.saved = list,
                Err(e) => app.log(LogKind::Error, e),
            }
            if !had_files {
                // Saved SQLite files open straight away; servers wait for a double-click.
                let files: Vec<SavedConnection> = app.saved.iter().filter(|s| s.kind == Kind::Sqlite && std::path::Path::new(&s.path).exists()).cloned().collect();
                for sc in files {
                    match sc.connect() {
                        Ok(ds) => app.sources.push(ds),
                        Err(e) => app.log(LogKind::Error, format!("Cannot open {}: {e}", sc.name)),
                    }
                }
            }
        }
        for f in files {
            let shown = f.to_string_lossy().into_owned();
            match open_arg(&shown) {
                Ok(ds) => app.sources.push(ds),
                Err(e) => {
                    let shown = hide_password(&shown);
                    eprintln!("Cannot open {shown}: {e}");
                    app.log(LogKind::Error, format!("Cannot open {shown}: {e}"));
                }
            }
        }
        let demo = app.sources.is_empty() && app.saved.is_empty();
        if demo {
            match DataSource::in_memory("demo", db::DEMO_SCRIPT) {
                Ok(ds) => app.sources.push(ds),
                Err(e) => eprintln!("Cannot create the sample database: {e}"),
            }
        }
        if !app.sources.is_empty() {
            for i in 0..app.sources.len() {
                app.expand_default(i);
            }
            let text = if demo {
                "-- Run the statement under the caret with ⌘⏎ (Ctrl+Enter)\nselect c.name, c.city, o.quantity, p.title, p.price\nfrom orders o\n  join customers c on c.id = o.customer_id\n  join products p on p.id = o.product_id\norder by o.ordered_on;\n\nselect * from order_totals;\n".to_string()
            } else {
                String::new()
            };
            app.new_console(0, text);
            if demo {
                // Show a first result so the window isn't empty.
                if let Some(Tab::Console(c)) = app.tabs.get_mut(0) {
                    c.caret = c.text.find("select").unwrap_or(0) + 1;
                }
                app.run_console(0);
            }
        }
        if app.screenshot.is_none() {
            let ctx = cc.egui_ctx.clone();
            app.update_rx = update::check(false, move || ctx.request_repaint());
        }
        if app.status.is_empty() {
            app.status = match app.sources.len() {
                0 if !app.saved.is_empty() => "Double-click a saved connection to connect".into(),
                0 => "No data sources. Add one with + in the Database Explorer.".into(),
                n => format!("{n} data source{} connected", if n == 1 { "" } else { "s" }),
            };
        }
        app
    }

    fn check_for_updates(&mut self, ctx: &egui::Context) {
        if self.update_rx.is_some() && self.update_manual {
            return;
        }
        let ctx = ctx.clone();
        self.update_manual = true;
        self.update_msg = Some("Checking for updates…".into());
        self.show_update = true;
        self.update_rx = update::check(true, move || ctx.request_repaint());
    }

    /// Move a finished download into `staged`, or report why it failed.
    fn poll_install(&mut self) {
        let Some(job) = &self.install_job else { return };
        match job.stage() {
            install::Stage::Ready(st) => {
                self.status = format!("Rowcraft {} is ready · restart to finish", st.version);
                self.staged = Some(st);
                self.show_update = true;
            }
            install::Stage::Failed(e) => {
                self.log(LogKind::Error, format!("[{}] Update failed: {e}", now_stamp()));
                self.update_msg = Some(format!("The update couldn't be installed: {e}"));
                self.show_update = true;
            }
            install::Stage::Cancelled => self.status = "Update cancelled".into(),
            _ => return,
        }
        self.install_job = None;
    }

    /// Take the background check's answer once it has arrived.
    fn poll_update(&mut self) {
        self.poll_install();
        let Some(rx) = &self.update_rx else { return };
        let outcome = match rx.try_recv() {
            Ok(o) => o,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => update::Outcome::Failed("The update check stopped unexpectedly".into()),
        };
        self.update_rx = None;
        let manual = std::mem::take(&mut self.update_manual);
        match outcome {
            update::Outcome::Available(_) if self.staged.is_some() || self.install_job.is_some() => {}
            update::Outcome::Available(r) => {
                self.status = format!("Rowcraft {} is available", r.version);
                self.log(LogKind::Info, format!("[{}] Rowcraft {} is available (this is {})", now_stamp(), r.version, update::CURRENT));
                self.update = Some(r);
                self.update_msg = None;
            }
            update::Outcome::UpToDate if manual => {
                self.update = None;
                self.update_msg = Some(format!("Rowcraft {} is the latest version.", update::CURRENT));
            }
            update::Outcome::Failed(e) if manual => self.update_msg = Some(format!("Couldn't check for updates: {e}")),
            // A quiet automatic check: nothing new, or offline.
            _ => {}
        }
    }

    fn update_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_update {
            return;
        }
        let mut open = true;
        let mut close = false;
        egui::Window::new("Software Update").id(egui::Id::unique("update_dialog")).open(&mut open).collapsible(false).resizable(false).default_width(380.0).anchor(Align2::CENTER_CENTER, Vec2::ZERO).show(ctx, |ui| {
            if let Some(st) = self.staged.clone() {
                ui.label(RichText::new(format!("Rowcraft {} is ready to install", st.version)).strong().color(theme::TEXT_BRIGHT));
                ui.label(RichText::new("Restart now to finish, or it's installed when you quit Rowcraft.").color(theme::TEXT_DIM));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Restart Now").clicked() {
                        self.relaunch = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        close = true;
                    }
                    if ui.button("Don't Install").clicked() {
                        install::discard(&st);
                        self.staged = None;
                        self.status = "The downloaded update was discarded".into();
                        close = true;
                    }
                    if ui.button("Later").clicked() {
                        close = true;
                    }
                });
            } else if let Some(job) = &self.install_job {
                let stage = job.stage();
                match &stage {
                    install::Stage::Downloading { done, total } => {
                        let mb = |b: u64| b as f32 / 1_048_576.0;
                        let (frac, text) = if *total > 0 {
                            (*done as f32 / *total as f32, format!("Downloading… {:.1} of {:.1} MB", mb(*done), mb(*total)))
                        } else {
                            (0.0, format!("Downloading… {:.1} MB", mb(*done)))
                        };
                        ui.label(text);
                        ui.add(egui::ProgressBar::new(frac).desired_width(340.0));
                    }
                    _ => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Preparing the update…");
                        });
                    }
                }
                ui.add_space(8.0);
                if matches!(stage, install::Stage::Downloading { .. }) && ui.button("Cancel").clicked() {
                    job.cancel();
                }
            } else if let Some(r) = self.update.clone() {
                ui.label(RichText::new(format!("Rowcraft {} is available", r.version)).strong().color(theme::TEXT_BRIGHT));
                ui.label(RichText::new(format!("You have {}.", update::CURRENT)).color(theme::TEXT_DIM));
                if !r.notes.is_empty() {
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                        ui.label(RichText::new(&r.notes).color(theme::TEXT));
                    });
                }
                if let Some(m) = &self.update_msg {
                    ui.add_space(6.0);
                    ui.label(RichText::new(m).color(theme::ERROR));
                }
                let can_install = r.download.is_some() && r.digest.is_some() && install::unsupported_reason().is_none();
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if can_install {
                        if ui.button("Install Update").clicked() {
                            let wake = ctx.clone();
                            self.update_msg = None;
                            self.install_job = Some(install::start(r.clone(), move || wake.request_repaint()));
                        }
                    } else {
                        let label = if r.download.is_some() { "Download" } else { "Open Release Page" };
                        let mut b = ui.button(label);
                        if let Some(why) = install::unsupported_reason() {
                            b = b.on_hover_text(why);
                        }
                        if b.clicked() {
                            ctx.open_url(egui::OpenUrl::new_tab(r.link()));
                            close = true;
                        }
                    }
                    if ui.button("Release Notes").clicked() {
                        ctx.open_url(egui::OpenUrl::new_tab(&r.page));
                    }
                    if ui.button("Skip This Version").clicked() {
                        update::skip(&r.version);
                        self.update = None;
                        self.status = format!("Rowcraft {} skipped", r.version);
                        close = true;
                    }
                    if ui.button("Later").clicked() {
                        close = true;
                    }
                });
                if can_install {
                    if ui.small_button("Download the installer instead").clicked() {
                        ctx.open_url(egui::OpenUrl::new_tab(r.link()));
                    }
                } else if let Some(why) = install::unsupported_reason() {
                    ui.label(RichText::new(why).color(theme::TEXT_DIM).size(11.0));
                }
            } else {
                ui.label(self.update_msg.as_deref().unwrap_or(""));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(self.update_rx.is_none(), egui::Button::new("Check Again")).clicked() {
                        self.check_for_updates(ctx);
                    }
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            }
        });
        if !open || close {
            self.show_update = false;
        }
    }

    fn log(&mut self, kind: LogKind, text: String) {
        self.output.push(LogLine { kind, text });
        if self.output.len() > 2000 {
            self.output.drain(..500);
        }
    }

    fn new_console(&mut self, source: usize, text: String) {
        let title = if self.console_counter == 0 { "console".to_string() } else { format!("console_{}", self.console_counter) };
        self.console_counter += 1;
        let caret = text.len();
        self.tabs.push(Tab::Console(Console { title, source, text, caret, selection: None, results: Vec::new(), shown_result: None, editor_id: None, popup: None }));
        self.active = self.tabs.len() - 1;
    }

    /// Open the data source, its default schema and that schema's tables in the tree.
    fn expand_default(&mut self, i: usize) {
        self.expanded.insert(format!("ds:{i}"));
        if let Some(s) = self.sources[i].default_schema() {
            self.expanded.insert(format!("ds:{i}/{s}"));
            self.expanded.insert(format!("ds:{i}/{s}/tables"));
        }
    }

    fn open_table(&mut self, source: usize, schema: String, table: String) {
        if let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::Table(tt) if tt.source == source && tt.schema == schema && tt.table == table)) {
            self.active = i;
            return;
        }
        let ds = &self.sources[source];
        let editable = ds.find_table(&schema, &table).map(|t| !t.is_view && t.has_row_key).unwrap_or(false);
        let qualified = format!("{}.{}", sql::quote_ident(&schema), sql::quote_ident(&table));
        self.tabs.push(Tab::Table(TableTab { source, schema, table, qualified, where_text: String::new(), order_text: String::new(), editable, grid: None, error: None }));
        self.active = self.tabs.len() - 1;
        let idx = self.active;
        self.load_table(idx, 0);
    }

    fn table_sql(t: &TableTab, key_column: Option<&str>) -> String {
        let key = key_column.map(|k| format!("{k}, ")).unwrap_or_default();
        let mut s = format!("SELECT {key}* FROM {}", t.qualified);
        if !t.where_text.trim().is_empty() {
            s.push_str(&format!(" WHERE {}", t.where_text.trim()));
        }
        if !t.order_text.trim().is_empty() {
            s.push_str(&format!(" ORDER BY {}", t.order_text.trim()));
        }
        s
    }

    fn load_table(&mut self, idx: usize, skip: usize) {
        let Some(Tab::Table(t)) = self.tabs.get_mut(idx) else { return };
        let ds = &mut self.sources[t.source];
        if let Err(e) = ds.reconnect_if_closed() {
            t.error = Some(e.clone());
            self.status = e;
            return;
        }
        let key = t.editable.then(|| ds.conn.row_key_column());
        let q = Self::table_sql(t, key);
        let page_size = t.grid.as_ref().map(|g| g.page_size).unwrap_or(db::DEFAULT_PAGE_SIZE);
        match ds.conn.run(&q, skip, page_size, t.editable) {
            Ok(Outcome::Rows(page)) => {
                let msg = Outcome::Rows(page.clone()).message();
                match t.grid.as_mut() {
                    Some(g) => g.replace_page(page),
                    None => t.grid = Some(Grid::new(page)),
                }
                t.error = None;
                self.status = msg;
            }
            Ok(other) => self.status = other.message(),
            Err(e) => {
                t.error = Some(e.clone());
                self.status = e;
            }
        }
    }

    /// Run the selection, or the statement under the caret, in console `idx`.
    fn run_console(&mut self, idx: usize) {
        let Some(Tab::Console(c)) = self.tabs.get(idx) else { return };
        let text = c.text.clone();
        let source = c.source;
        let stmts: Vec<String> = match &c.selection {
            Some(r) if r.end > r.start && r.end <= text.len() => {
                let sel = &text[r.clone()];
                sql::split_statements(sel).into_iter().map(|r| sel[r].to_string()).collect()
            }
            _ => sql::statement_at(&text, c.caret).map(|r| vec![text[r].to_string()]).unwrap_or_default(),
        };
        if stmts.is_empty() {
            self.status = "Nothing to run".into();
            return;
        }
        let mut new_results = Vec::new();
        let mut had_error = false;
        if let Err(e) = self.sources[source].reconnect_if_closed() {
            self.log(LogKind::Error, format!("[{}] {e}", now_stamp()));
            self.status = e;
            return;
        }
        for s in stmts {
            let ds_name = self.sources[source].name.clone();
            self.log(LogKind::Query, format!("{ds_name}> {s}"));
            self.history.push(HistoryItem { when: now_stamp(), source: ds_name, sql: s.clone() });
            let ds = &self.sources[source];
            ds.ensure_tx();
            match ds.conn.run(&s, 0, db::DEFAULT_PAGE_SIZE, false) {
                Ok(outcome) => {
                    let msg = outcome.message();
                    self.log(LogKind::Info, format!("[{}] {msg}", now_stamp()));
                    self.status = msg;
                    if let Outcome::Rows(page) = outcome {
                        let n = new_results.len() + 1;
                        new_results.push(ResultTab { title: result_title(&s, n), sql: s.clone(), source, grid: Grid::new(page) });
                    }
                    if matches!(sql::first_keyword(&s).as_str(), "CREATE" | "DROP" | "ALTER" | "COMMENT") {
                        let _ = self.sources[source].refresh();
                    }
                }
                Err(e) => {
                    let msg = format!("[{}] {e}", now_stamp());
                    self.log(LogKind::Error, msg);
                    self.status = e;
                    had_error = true;
                    break;
                }
            }
        }
        if let Some(Tab::Console(c)) = self.tabs.get_mut(idx) {
            if !new_results.is_empty() {
                c.results = new_results;
                c.shown_result = Some(c.results.len() - 1);
            } else if had_error || c.results.is_empty() {
                c.shown_result = None;
            }
        }
    }

    fn page_result(&mut self, tab: usize, ri: usize, act: GridAction) {
        let Some(Tab::Console(c)) = self.tabs.get_mut(tab) else { return };
        let Some(r) = c.results.get_mut(ri) else { return };
        let ds = &self.sources[r.source];
        if let Some(skip) = Self::paging_skip(&ds.conn, &r.sql, &mut r.grid, act) {
            match ds.conn.run(&r.sql, skip, r.grid.page_size, false) {
                Ok(Outcome::Rows(page)) => {
                    let msg = Outcome::Rows(page.clone()).message();
                    r.grid.replace_page(page);
                    self.status = msg;
                }
                Ok(o) => self.status = o.message(),
                Err(e) => self.status = e,
            }
        }
    }

    /// Work out where the next page starts; None when nothing needs reloading.
    fn paging_skip(conn: &db::Conn, sql_text: &str, g: &mut Grid, act: GridAction) -> Option<usize> {
        let size = g.page_size.max(1);
        let start = g.page.start;
        match act {
            GridAction::None => None,
            GridAction::FirstPage => Some(0),
            GridAction::PrevPage => Some(start.saturating_sub(size)),
            GridAction::NextPage => Some(start + size),
            GridAction::LastPage => {
                let total = conn.count_rows(sql_text).ok()?;
                g.total = Some(total);
                Some(((total.max(1) as usize - 1) / size) * size)
            }
            GridAction::CountRows => {
                g.total = conn.count_rows(sql_text).ok();
                None
            }
        }
    }

    fn submit_table(&mut self, idx: usize) {
        let Some(Tab::Table(t)) = self.tabs.get_mut(idx) else { return };
        let Some(g) = t.grid.as_mut() else { return };
        if !g.has_changes() {
            return;
        }
        let ds = &self.sources[t.source];
        let table = t.qualified.clone();
        let key_col = ds.conn.row_key_column();
        let cols = g.page.columns.clone();
        let to_value = |s: &String| -> Param {
            if s == NULL_MARK {
                Param::Null
            } else {
                Param::Text(s.clone())
            }
        };
        let mut statements: Vec<(String, Vec<Param>)> = Vec::new();
        for (&(r, c), v) in &g.edits {
            if r >= g.page.rows.len() || g.deleted.contains(&r) {
                continue;
            }
            if let Some(Some(key)) = g.page.keys.get(r) {
                statements.push((
                    format!("UPDATE {table} SET {} = ? WHERE {key_col} = ?", sql::quote_ident(&cols[c])),
                    vec![to_value(v), Param::RowKey(key.clone())],
                ));
            }
        }
        for n in 0..g.new_rows {
            let r = g.page.rows.len() + n;
            let mut names = Vec::new();
            let mut vals = Vec::new();
            for (c, name) in cols.iter().enumerate() {
                if let Some(v) = g.edits.get(&(r, c)) {
                    names.push(sql::quote_ident(name));
                    vals.push(to_value(v));
                }
            }
            if names.is_empty() {
                statements.push((format!("INSERT INTO {table} DEFAULT VALUES"), vec![]));
            } else {
                let marks = vec!["?"; names.len()].join(", ");
                statements.push((format!("INSERT INTO {table} ({}) VALUES ({marks})", names.join(", ")), vals));
            }
        }
        for &r in &g.deleted {
            if let Some(Some(key)) = g.page.keys.get(r) {
                statements.push((format!("DELETE FROM {table} WHERE {key_col} = ?"), vec![Param::RowKey(key.clone())]));
            }
        }
        ds.ensure_tx();
        let ds_name = ds.name.clone();
        let mut logs = Vec::new();
        let mut error = None;
        let started = std::time::Instant::now();
        let mut affected = 0usize;
        for (s, vals) in &statements {
            logs.push((LogKind::Query, format!("{ds_name}> {}", ds.conn.preview(s, vals))));
            match ds.conn.exec_params(s, vals) {
                Ok(n) => affected += n,
                Err(e) => {
                    error = Some(e);
                    break;
                }
            }
        }
        let skip = g.page.start;
        for (k, l) in logs {
            self.log(k, l);
        }
        match error {
            Some(e) => {
                self.log(LogKind::Error, format!("[{}] {e}", now_stamp()));
                self.status = e;
            }
            None => {
                let msg = Outcome::Affected { rows: affected, elapsed: started.elapsed() }.message();
                self.log(LogKind::Info, format!("[{}] {msg}", now_stamp()));
                self.load_table(idx, skip);
                self.status = msg;
            }
        }
    }

    fn remove_source(&mut self, i: usize) {
        self.sources.remove(i);
        let mut k = 0;
        self.tabs.retain(|t| t.source() != i);
        for t in &mut self.tabs {
            let s = t.source_mut();
            if *s > i {
                *s -= 1;
            }
            k += 1;
        }
        let _ = k;
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        self.expanded.retain(|e| !e.starts_with("ds:"));
        self.status = "Data source removed".into();
    }

    /// Settings typed into the PostgreSQL part of the dialog.
    fn dialog_pg_settings(&self) -> Result<PgSettings, String> {
        let mut s = self.add_pg.clone();
        s.host = s.host.trim().to_string();
        s.user = s.user.trim().to_string();
        s.database = s.database.trim().to_string();
        s.port = self.add_port.trim().parse().map_err(|_| "Port must be a number".to_string())?;
        if s.host.is_empty() {
            return Err("Enter a host".into());
        }
        Ok(s)
    }

    /// Settings typed into the ClickHouse part of the dialog.
    /// Settings typed into the SQL Server part of the dialog.
    fn dialog_ms_settings(&self) -> Result<MsSettings, String> {
        let mut s = self.add_ms.clone();
        s.host = s.host.trim().to_string();
        s.user = s.user.trim().to_string();
        s.database = s.database.trim().to_string();
        s.port = self.add_ms_port.trim().parse().map_err(|_| "Port must be a number".to_string())?;
        if s.host.is_empty() {
            return Err("Enter a host".into());
        }
        if s.database.is_empty() {
            s.database = "master".into();
        }
        Ok(s)
    }

    fn dialog_ch_settings(&self) -> Result<ChSettings, String> {
        let mut s = self.add_ch.clone();
        s.host = s.host.trim().to_string();
        s.user = s.user.trim().to_string();
        s.database = s.database.trim().to_string();
        s.port = self.add_ch_port.trim().parse().map_err(|_| "Port must be a number".to_string())?;
        if s.host.is_empty() {
            return Err("Enter a host".into());
        }
        if s.database.is_empty() {
            s.database = "default".into();
        }
        Ok(s)
    }

    fn add_source_from_dialog(&mut self) {
        let opened = match self.add_driver {
            Driver::Sqlite => {
                if self.add_path.trim().is_empty() {
                    self.add_msg = Some((false, "Choose a database file".into()));
                    return;
                }
                DataSource::open(PathBuf::from(self.add_path.trim()))
            }
            Driver::Postgres => self.dialog_pg_settings().and_then(DataSource::postgres),
            Driver::ClickHouse => self.dialog_ch_settings().and_then(DataSource::clickhouse),
            Driver::Mssql => self.dialog_ms_settings().and_then(DataSource::mssql),
        };
        match opened {
            Ok(mut ds) => {
                if !self.add_name.trim().is_empty() {
                    ds.name = self.add_name.trim().to_string();
                }
                // Editing a saved connection replaces the open copy of it.
                if let Some(id) = self.add_editing.clone() {
                    if let Some(i) = self.sources.iter().position(|d| d.saved_id.as_deref() == Some(id.as_str())) {
                        self.remove_source(i);
                    }
                }
                let mut note = None;
                if self.add_save {
                    let id = self.add_editing.clone().unwrap_or_else(store::new_id);
                    let (sc, password) = self.dialog_saved(id.clone(), ds.name.clone());
                    note = self.store_saved(sc, &password);
                    ds.saved_id = Some(id);
                } else if let Some(id) = self.add_editing.clone() {
                    self.forget_saved(&id);
                }
                self.sources.push(ds);
                let i = self.sources.len() - 1;
                self.expand_default(i);
                self.new_console(i, String::new());
                self.show_add = false;
                self.add_editing = None;
                self.status = match note {
                    Some(n) => n,
                    None if self.add_save => format!("Connected to {} · connection saved", self.sources[i].name),
                    None => format!("Connected to {}", self.sources[i].name),
                };
            }
            Err(e) => self.add_msg = Some((false, e)),
        }
    }

    /// The dialog's settings as a saved connection, plus the typed password.
    fn dialog_saved(&self, id: String, name: String) -> (SavedConnection, String) {
        let keep = self.add_save_password;
        match self.add_driver {
            Driver::Sqlite => {
                let p = PathBuf::from(self.add_path.trim());
                let full = std::fs::canonicalize(&p).unwrap_or(p);
                (SavedConnection::sqlite(id, name, &full.display().to_string()), String::new())
            }
            Driver::Postgres => {
                let s = self.dialog_pg_settings().unwrap_or_else(|_| self.add_pg.clone());
                (SavedConnection::postgres(id, name, &s, keep), s.password)
            }
            Driver::ClickHouse => {
                let s = self.dialog_ch_settings().unwrap_or_else(|_| self.add_ch.clone());
                (SavedConnection::clickhouse(id, name, &s, keep), s.password)
            }
            Driver::Mssql => {
                let s = self.dialog_ms_settings().unwrap_or_else(|_| self.add_ms.clone());
                (SavedConnection::mssql(id, name, &s, keep), s.password)
            }
        }
    }

    /// Remember a connection: details to the settings file, the password to
    /// the system keychain. Returns a message when something couldn't be saved.
    fn store_saved(&mut self, mut sc: SavedConnection, password: &str) -> Option<String> {
        let mut note = None;
        if sc.kind == Kind::Sqlite || !sc.save_password {
            sc.save_password = false;
            let _ = store::delete_password(&sc.id);
        } else if password.is_empty() {
            // Nothing to keep (e.g. ClickHouse's default user); connect with an empty password.
            let _ = store::delete_password(&sc.id);
        } else if let Err(e) = store::set_password(&sc.id, password) {
            sc.save_password = false;
            note = Some(format!("Connection saved, but the password couldn't be stored in the keychain: {e}"));
        }
        match self.saved.iter_mut().find(|s| s.id == sc.id) {
            Some(slot) => *slot = sc,
            None => self.saved.push(sc),
        }
        if let Err(e) = store::save(&self.saved) {
            note = Some(e);
        }
        note
    }

    fn forget_saved(&mut self, id: &str) {
        let Some(pos) = self.saved.iter().position(|s| s.id == id) else { return };
        let sc = self.saved.remove(pos);
        let _ = store::delete_password(id);
        for ds in &mut self.sources {
            if ds.saved_id.as_deref() == Some(id) {
                ds.saved_id = None;
            }
        }
        self.status = match store::save(&self.saved) {
            Ok(()) => format!("Forgot the saved connection {}", sc.name),
            Err(e) => e,
        };
    }

    /// Open the data source dialog empty, for a new connection.
    fn open_new_dialog(&mut self) {
        self.show_add = true;
        self.add_msg = None;
        self.add_editing = None;
        self.add_save = true;
        self.add_save_password = true;
        self.add_name.clear();
        self.add_path.clear();
        self.add_url.clear();
        self.add_pg = PgSettings::default();
        self.add_port = self.add_pg.port.to_string();
        self.add_ch = ChSettings::default();
        self.add_ch_port = self.add_ch.port.to_string();
        self.add_ms = MsSettings::default();
        self.add_ms_port = self.add_ms.port.to_string();
    }

    /// Open the data source dialog filled in from a saved connection.
    fn edit_saved(&mut self, id: &str) {
        let Some(sc) = self.saved.iter().find(|s| s.id == id).cloned() else { return };
        self.open_new_dialog();
        self.add_editing = Some(sc.id.clone());
        self.add_save_password = sc.save_password || sc.kind == Kind::Sqlite;
        self.add_name = sc.name.clone();
        let password = sc.password();
        match sc.kind {
            Kind::Sqlite => {
                self.add_driver = Driver::Sqlite;
                self.add_path = sc.path.clone();
            }
            Kind::Postgres => {
                self.add_driver = Driver::Postgres;
                self.add_pg = sc.pg_settings(password);
                self.add_port = sc.port.to_string();
            }
            Kind::Clickhouse => {
                self.add_driver = Driver::ClickHouse;
                self.add_ch = sc.ch_settings(password);
                self.add_ch_port = sc.port.to_string();
            }
            Kind::Mssql => {
                self.add_driver = Driver::Mssql;
                self.add_ms = sc.ms_settings(password);
                self.add_ms_port = sc.port.to_string();
            }
        }
    }

    fn connect_saved(&mut self, id: &str) {
        if let Some(i) = self.sources.iter().position(|d| d.saved_id.as_deref() == Some(id)) {
            self.expand_default(i);
            return;
        }
        let Some(sc) = self.saved.iter().find(|s| s.id == id).cloned() else { return };
        if sc.kind != Kind::Sqlite && !sc.save_password && !sc.windows_auth {
            // No stored password: ask for it.
            self.edit_saved(id);
            self.add_msg = Some((false, "Enter the password to connect".into()));
            return;
        }
        match sc.connect() {
            Ok(ds) => {
                self.sources.push(ds);
                let i = self.sources.len() - 1;
                self.expand_default(i);
                self.new_console(i, String::new());
                self.status = format!("Connected to {}", sc.name);
            }
            Err(e) => {
                self.edit_saved(id);
                self.add_msg = Some((false, e));
            }
        }
    }

    // ───────────────────────────── UI ─────────────────────────────

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let run = KeyboardShortcut::new(Modifiers::COMMAND, Key::Enter);
        if ctx.input_mut(|i| i.consume_shortcut(&run)) {
            match self.tabs.get(self.active) {
                Some(Tab::Console(_)) => self.run_console(self.active),
                Some(Tab::Table(_)) => self.submit_table(self.active),
                None => {}
            }
        }
        let new_console = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::L);
        if ctx.input_mut(|i| i.consume_shortcut(&new_console)) && !self.sources.is_empty() {
            let s = self.tabs.get(self.active).map(|t| t.source()).unwrap_or(0);
            self.new_console(s, String::new());
        }
        let history = KeyboardShortcut::new(Modifiers::COMMAND, Key::E);
        if ctx.input_mut(|i| i.consume_shortcut(&history)) {
            self.show_history = !self.show_history;
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("main_toolbar")
            .exact_size(40.0)
            .frame(egui::Frame::NONE.fill(theme::TOOLBAR_BG).inner_margin(egui::Margin::symmetric(10, 6)))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    // Neutral app mark: a rounded gradient-like square.
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                    ui.painter().rect_filled(r, 5.0, Color32::from_rgb(0x22, 0xB4, 0x8C));
                    ui.painter().rect_filled(Rect::from_min_max(r.center(), r.max), 3.0, Color32::from_rgb(0x8E, 0x5B, 0xE8));
                    ui.add_space(6.0);
                    let project = self.sources.first().map(|s| s.name.clone()).unwrap_or_else(|| "No project".into());
                    ui.label(RichText::new(project).strong().color(theme::TEXT_BRIGHT));
                    ui.label(RichText::new("⌄").color(theme::TEXT_DIM));
                    ui.add_space(12.0);
                    let active_source = self.tabs.get(self.active).map(|t| t.source());
                    if let Some(s) = active_source {
                        theme::glyph(ui, "◆", theme::ICON_DB);
                        ui.label(RichText::new(&self.sources[s].name).color(theme::TEXT));
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.update.is_some() || self.staged.is_some() {
                            let (text, tip) = match (&self.staged, &self.update) {
                                (Some(st), _) => ("⬆ Restart to Update", format!("Rowcraft {} is ready to install", st.version)),
                                (None, Some(r)) if self.install_job.is_some() => ("⬆ Updating…", format!("Downloading Rowcraft {}", r.version)),
                                (None, Some(r)) => ("⬆ Update", format!("Rowcraft {} is available", r.version)),
                                (None, None) => unreachable!(),
                            };
                            let b = egui::Button::new(RichText::new(text).color(theme::RUN_GREEN).size(12.0)).frame(false);
                            if ui.add(b).on_hover_text(tip).clicked() {
                                self.show_update = true;
                            }
                        } else if theme::icon_button(ui, "⟳", true, &format!("Check for Updates (Rowcraft {})", update::CURRENT)).clicked() {
                            let ctx = ui.ctx().clone();
                            self.check_for_updates(&ctx);
                        }
                        if theme::icon_button(ui, "⏱", true, "Query History (⌘E)").clicked() {
                            self.show_history = !self.show_history;
                        }
                        if let Some(s) = active_source {
                            let pending = self.sources[s].pending_tx();
                            if theme::icon_button(ui, "↶", pending, "Rollback").clicked() {
                                match self.sources[s].rollback() {
                                    Ok(()) => {
                                        self.log(LogKind::Info, format!("[{}] Rollback", now_stamp()));
                                        self.status = "Rolled back".into();
                                    }
                                    Err(e) => self.status = e,
                                }
                            }
                            if theme::icon_button(ui, "✔", pending, "Commit").clicked() {
                                match self.sources[s].commit() {
                                    Ok(()) => {
                                        self.log(LogKind::Info, format!("[{}] Commit", now_stamp()));
                                        self.status = "Committed".into();
                                    }
                                    Err(e) => self.status = e,
                                }
                            }
                            let ds = &mut self.sources[s];
                            let label = format!("Tx: {}", if ds.manual_tx { "Manual" } else { "Auto" });
                            // ClickHouse has no transactions, so there is nothing to choose.
                            if ds.conn.supports_transactions() { egui::ComboBox::from_id_salt("tx_mode").selected_text(label).width(96.0).show_ui(ui, |ui| {
                                ui.selectable_value(&mut ds.manual_tx, false, "Auto").on_hover_text("Changes submitted to the database are auto-committed");
                                ui.selectable_value(&mut ds.manual_tx, true, "Manual").on_hover_text("Manually commit changes submitted to the database");
                            }); }
                        }
                        let run_enabled = matches!(self.tabs.get(self.active), Some(Tab::Console(_)));
                        let run = ui.add_enabled(
                            run_enabled,
                            egui::Button::new(RichText::new("▶").color(theme::RUN_GREEN).size(14.0)).frame(false).min_size(Vec2::new(26.0, 24.0)),
                        );
                        if run.on_hover_text("Execute (⌘⏎)").clicked() {
                            self.run_console(self.active);
                        }
                    });
                });
            });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("status_bar")
            .exact_size(24.0)
            .frame(egui::Frame::NONE.fill(theme::TOOLBAR_BG).inner_margin(egui::Margin::symmetric(10, 3)))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let color = if self.status.starts_with('[') { theme::ERROR } else { theme::TEXT_DIM };
                    ui.label(RichText::new(&self.status).color(color).size(12.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(t) = self.tabs.get(self.active) {
                            let ds = &self.sources[t.source()];
                            ui.label(RichText::new(&ds.version).color(theme::TEXT_DIM).size(12.0));
                            ui.label(RichText::new(format!("{}  ·  {}", ds.name, if ds.manual_tx { "Tx: Manual" } else { "Tx: Auto" })).color(theme::TEXT_DIM).size(12.0));
                        }
                    });
                });
            });
    }

    fn tree_row(&mut self, ui: &mut egui::Ui, depth: usize, id: &str, has_children: bool, icon: &str, icon_color: Color32, label: &str, extra: &str) -> egui::Response {
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 22.0), Sense::click());
        let selected = self.tree_selected.as_deref() == Some(id);
        let p = ui.painter();
        if selected {
            p.rect_filled(rect, 4.0, theme::ROW_SELECTED);
        } else if resp.hovered() {
            p.rect_filled(rect, 4.0, theme::HOVER);
        }
        let x0 = rect.min.x + 6.0 + depth as f32 * 16.0;
        let open = self.expanded.contains(id);
        if has_children {
            p.text(Pos2::new(x0 + 5.0, rect.center().y), Align2::CENTER_CENTER, if open { "⏷" } else { "⏵" }, FontId::proportional(10.0), theme::TEXT_DIM);
        }
        p.text(Pos2::new(x0 + 20.0, rect.center().y), Align2::CENTER_CENTER, icon, FontId::proportional(12.0), icon_color);
        let g = p.text(Pos2::new(x0 + 31.0, rect.center().y), Align2::LEFT_CENTER, label, FontId::proportional(13.0), theme::TEXT_BRIGHT);
        if !extra.is_empty() {
            p.text(Pos2::new(g.max.x + 6.0, rect.center().y), Align2::LEFT_CENTER, extra, FontId::proportional(12.5), theme::TEXT_DIM);
        }
        let arrow_hit = resp.clicked() && resp.interact_pointer_pos().map_or(false, |pos| pos.x < x0 + 14.0);
        if has_children && (arrow_hit || resp.double_clicked()) {
            if open {
                self.expanded.remove(id);
            } else {
                self.expanded.insert(id.to_string());
            }
        }
        if resp.clicked() || resp.secondary_clicked() {
            self.tree_selected = Some(id.to_string());
        }
        resp
    }

    fn explorer(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        egui::Panel::left("explorer")
            .resizable(true)
            .default_size(270.0)
            .min_size(180.0)
            .frame(egui::Frame::NONE.fill(theme::PANEL_BG).inner_margin(egui::Margin { left: 6, right: 6, top: 6, bottom: 6 }))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Database Explorer").strong().color(theme::TEXT_BRIGHT));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::icon_button(ui, "⟳", !self.sources.is_empty(), "Refresh").clicked() {
                            for i in 0..self.sources.len() {
                                actions.push(Action::RefreshSource(i));
                            }
                        }
                        if theme::icon_button(ui, "+", true, "New data source").clicked() {
                            self.open_new_dialog();
                        }
                    });
                });
                ui.add_space(4.0);
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for si in 0..self.sources.len() {
                        self.source_tree(ui, si, actions);
                    }
                    self.saved_rows(ui, actions);
                    if self.sources.is_empty() && self.saved.is_empty() {
                        ui.add_space(20.0);
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new("Create a data source with +").color(theme::TEXT_DIM));
                        });
                    }
                });
            });
    }

    /// Saved connections that aren't open, shown dimmed under the open ones.
    fn saved_rows(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let closed: Vec<SavedConnection> =
            self.saved.iter().filter(|s| !self.sources.iter().any(|d| d.saved_id.as_deref() == Some(s.id.as_str()))).cloned().collect();
        for sc in closed {
            let color = match sc.kind {
                Kind::Sqlite => theme::ICON_DB,
                Kind::Postgres => theme::ICON_PG,
                Kind::Clickhouse => theme::ICON_CH,
                Kind::Mssql => theme::ICON_MS,
            }
            .gamma_multiply(0.55);
            let resp = self.tree_row(ui, 0, &format!("saved:{}", sc.id), false, "◇", color, &sc.name, "not connected");
            if resp.double_clicked() {
                actions.push(Action::ConnectSaved(sc.id.clone()));
            }
            resp.on_hover_text(format!("{}\nDouble-click to connect", sc.describe())).context_menu(|ui| {
                if ui.button("Connect").clicked() {
                    actions.push(Action::ConnectSaved(sc.id.clone()));
                    ui.close();
                }
                if ui.button("Edit Connection…").clicked() {
                    actions.push(Action::EditSaved(sc.id.clone()));
                    ui.close();
                }
                ui.separator();
                if ui.button("Forget Saved Connection").clicked() {
                    actions.push(Action::ForgetSaved(sc.id.clone()));
                    ui.close();
                }
            });
        }
    }

    fn source_tree(&mut self, ui: &mut egui::Ui, si: usize, actions: &mut Vec<Action>) {
        let ds_id = format!("ds:{si}");
        // `is_pg` here means "a server with several schemas" (PostgreSQL or ClickHouse).
        let (name, location, schemas, is_pg, is_ch) = {
            let ds = &self.sources[si];
            (ds.name.clone(), ds.location.clone(), ds.schemas.clone(), ds.is_server(), ds.is_clickhouse())
        };
        let is_ms = self.sources[si].is_mssql();
        let icon_color = if is_ms {
            theme::ICON_MS
        } else if is_ch {
            theme::ICON_CH
        } else if is_pg {
            theme::ICON_PG
        } else {
            theme::ICON_DB
        };
        let icon = "◆";
        let extra = if is_pg { schemas.len().to_string() } else { String::new() };
        let r = self.tree_row(ui, 0, &ds_id, true, icon, icon_color, &name, &extra);
        let copy_label = if is_pg { "Copy Connection" } else { "Copy Path" };
        let saved_id = self.sources[si].saved_id.clone();
        r.on_hover_text(&location).context_menu(|ui| {
            if ui.button("New Query Console").clicked() {
                actions.push(Action::NewConsole(si));
                ui.close();
            }
            if ui.button("Refresh").clicked() {
                actions.push(Action::RefreshSource(si));
                ui.close();
            }
            if ui.button(copy_label).clicked() {
                actions.push(Action::Copy(location.clone()));
                ui.close();
            }
            ui.separator();
            match &saved_id {
                Some(id) => {
                    if ui.button("Edit Connection…").clicked() {
                        actions.push(Action::EditSaved(id.clone()));
                        ui.close();
                    }
                    if ui.button("Disconnect").clicked() {
                        actions.push(Action::RemoveSource(si));
                        ui.close();
                    }
                    if ui.button("Forget Saved Connection").clicked() {
                        actions.push(Action::ForgetSaved(id.clone()));
                        ui.close();
                    }
                }
                None => {
                    if ui.button("Remove Data Source").clicked() {
                        actions.push(Action::RemoveSource(si));
                        ui.close();
                    }
                }
            }
        });
        if !self.expanded.contains(&ds_id) {
            return;
        }
        for schema in &schemas {
        let schema_id = format!("{ds_id}/{}", schema.name);
        let count = (schema.tables.len() + schema.views.len()).to_string();
        self.tree_row(ui, 1, &schema_id, true, "▤", theme::TEXT_DIM, &schema.name, if is_pg { &count } else { "" });
        if !self.expanded.contains(&schema_id) {
            continue;
        }
        for (kind, list) in [("tables", &schema.tables), ("views", &schema.views)] {
            if list.is_empty() {
                continue;
            }
            let folder = format!("{schema_id}/{kind}");
            self.tree_row(ui, 2, &folder, true, "▭", theme::TEXT_DIM, kind, &list.len().to_string());
            if !self.expanded.contains(&folder) {
                continue;
            }
            for t in list {
                let tid = format!("{schema_id}/t:{}", t.name);
                let (icon, color) = if t.is_view { ("◫", theme::ICON_VIEW) } else { ("▦", theme::ICON_TABLE) };
                let resp = self.tree_row(ui, 3, &tid, true, icon, color, &t.name, &t.note);
                if resp.double_clicked() {
                    actions.push(Action::OpenTable(si, t.schema.clone(), t.name.clone()));
                }
                let ddl = t.ddl();
                let tname = t.name.clone();
                let tschema = t.schema.clone();
                // SQLite needs no schema prefix; PostgreSQL gets "schema"."table".
                let select_name = if is_pg { t.qualified() } else { sql::quote_ident(&tname) };
                resp.context_menu(|ui| {
                    if ui.button("Edit Data").clicked() {
                        actions.push(Action::OpenTable(si, tschema.clone(), tname.clone()));
                        ui.close();
                    }
                    if ui.button("New Query Console").clicked() {
                        actions.push(Action::NewConsole(si));
                        ui.close();
                    }
                    if ui.button("Insert SELECT into Console").clicked() {
                        actions.push(Action::InsertIntoConsole(format!("select * from {select_name};")));
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("Copy Name").clicked() {
                        actions.push(Action::Copy(tname.clone()));
                        ui.close();
                    }
                    if ui.button("Copy DDL").clicked() {
                        actions.push(Action::Copy(ddl.clone()));
                        ui.close();
                    }
                });
                if !self.expanded.contains(&tid) {
                    continue;
                }
                let cols_id = format!("{tid}/columns");
                self.tree_row(ui, 4, &cols_id, true, "▭", theme::TEXT_DIM, "columns", &t.columns.len().to_string());
                if self.expanded.contains(&cols_id) {
                    for c in &t.columns {
                        let mut ty = c.decl_type.to_lowercase();
                        if c.not_null {
                            ty.push_str(" not null");
                        }
                        if let Some(d) = &c.default {
                            ty.push_str(&format!(" = {d}"));
                        }
                        let (icon, color) = if c.pk { ("🔑", theme::ICON_KEY) } else { ("▪", theme::ICON_COLUMN) };
                        self.tree_row(ui, 5, &format!("{cols_id}/{}", c.name), false, icon, color, &c.name, &ty);
                    }
                }
                let pk: Vec<String> = t.columns.iter().filter(|c| c.pk).map(|c| c.name.clone()).collect();
                let groups: [(&str, Vec<String>); 4] = [
                    ("keys", if pk.is_empty() { vec![] } else { vec![format!("PRIMARY ({})", pk.join(", "))] }),
                    ("foreign keys", t.foreign_keys.clone()),
                    ("indexes", t.indexes.clone()),
                    ("triggers", t.triggers.clone()),
                ];
                for (gname, items) in groups {
                    if items.is_empty() {
                        continue;
                    }
                    let gid = format!("{tid}/{gname}");
                    self.tree_row(ui, 4, &gid, true, "▭", theme::TEXT_DIM, gname, &items.len().to_string());
                    if self.expanded.contains(&gid) {
                        for it in items {
                            self.tree_row(ui, 5, &format!("{gid}/{it}"), false, "•", theme::ICON_KEY, &it, "");
                        }
                    }
                }
            }
        }
        }
    }

    fn tab_strip(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let mut close: Option<usize> = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for i in 0..self.tabs.len() {
                let active = i == self.active;
                let title = self.tabs[i].title();
                let icon = match &self.tabs[i] {
                    Tab::Console(_) => ("▸", theme::ICON_DB),
                    Tab::Table(_) => ("▦", theme::ICON_TABLE),
                };
                let w = 52.0 + title.chars().count() as f32 * 7.4;
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 34.0), Sense::click());
                let p = ui.painter();
                if active {
                    p.rect_filled(rect, 0.0, theme::EDITOR_BG);
                    p.hline(rect.x_range(), rect.max.y - 1.5, Stroke::new(2.0, theme::ACCENT));
                } else if resp.hovered() {
                    p.rect_filled(rect, 0.0, theme::HOVER);
                }
                p.text(rect.left_center() + Vec2::new(12.0, 0.0), Align2::LEFT_CENTER, icon.0, FontId::proportional(12.0), icon.1);
                p.text(rect.left_center() + Vec2::new(26.0, 0.0), Align2::LEFT_CENTER, &title, FontId::proportional(13.0), if active { theme::TEXT_BRIGHT } else { theme::TEXT });
                let x_rect = Rect::from_center_size(rect.right_center() - Vec2::new(13.0, 0.0), Vec2::splat(14.0));
                let over_x = resp.hover_pos().map_or(false, |p| x_rect.contains(p));
                if active || resp.hovered() {
                    p.text(x_rect.center(), Align2::CENTER_CENTER, "×", FontId::proportional(13.0), if over_x { theme::TEXT_BRIGHT } else { theme::TEXT_DIM });
                }
                if resp.clicked() {
                    if over_x {
                        close = Some(i);
                    } else {
                        self.active = i;
                    }
                }
                if resp.middle_clicked() {
                    close = Some(i);
                }
            }
            if !self.sources.is_empty() && theme::icon_button(ui, "+", true, "New Query Console (⌘⇧L)").clicked() {
                let s = self.tabs.get(self.active).map(|t| t.source()).unwrap_or(0);
                actions.push(Action::NewConsole(s));
            }
        });
        if let Some(i) = close {
            self.tabs.remove(i);
            if self.active >= i && self.active > 0 {
                self.active -= 1;
            }
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
        }
    }

    fn console_editor(&mut self, ui: &mut egui::Ui, idx: usize) {
        let sources: Vec<String> = self.sources.iter().map(|s| s.name.clone()).collect();
        let mut run = false;
        let Some(Tab::Console(c)) = self.tabs.get_mut(idx) else { return };
        // Editor toolbar.
        egui::Frame::NONE.fill(theme::EDITOR_BG).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
            ui.horizontal(|ui| {
                let b = egui::Button::new(RichText::new("▶").color(theme::RUN_GREEN).size(14.0)).frame(false).min_size(Vec2::new(24.0, 22.0));
                if ui.add(b).on_hover_text("Execute (⌘⏎)").clicked() {
                    run = true;
                }
                ui.label(RichText::new("Playground").color(theme::TEXT_DIM).size(12.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    egui::ComboBox::from_id_salt(("console_source", idx))
                        .selected_text(RichText::new(format!("◆ {}", sources.get(c.source).cloned().unwrap_or_default())).size(12.5))
                        .show_ui(ui, |ui| {
                            for (i, s) in sources.iter().enumerate() {
                                ui.selectable_value(&mut c.source, i, s);
                            }
                        });
                });
            });
        });
        // Code completion: keys for the open list are taken before the editor sees them.
        let ctx = ui.ctx().clone();
        let focused = c.editor_id.map_or(false, |id| ctx.memory(|m| m.has_focus(id)));
        let mut accept: Option<usize> = None;
        let mut explicit = false;
        if focused {
            if let Some(p) = c.popup.as_mut() {
                let n = p.comp.items.len();
                ctx.input_mut(|i| {
                    if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                        p.selected = (p.selected + 1) % n;
                        p.scroll = true;
                    }
                    if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                        p.selected = (p.selected + n - 1) % n;
                        p.scroll = true;
                    }
                    if i.consume_key(Modifiers::NONE, Key::PageDown) {
                        p.selected = (p.selected + 8).min(n - 1);
                        p.scroll = true;
                    }
                    if i.consume_key(Modifiers::NONE, Key::PageUp) {
                        p.selected = p.selected.saturating_sub(8);
                        p.scroll = true;
                    }
                    if i.consume_key(Modifiers::NONE, Key::Enter) || i.consume_key(Modifiers::NONE, Key::Tab) {
                        accept = Some(p.selected);
                    }
                });
                if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                    c.popup = None;
                }
            }
            // Ctrl+Space lists names at the caret (as in the original's basic completion).
            explicit = ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Space));
        }
        if let Some(k) = accept {
            Self::accept_completion(c, k, &ctx);
        }
        let flavor = match self.sources.get(c.source) {
            Some(ds) if ds.is_mssql() => complete::Flavor::Mssql,
            Some(ds) if ds.is_clickhouse() => complete::Flavor::ClickHouse,
            Some(ds) if ds.is_server() => complete::Flavor::Postgres,
            _ => complete::Flavor::Sqlite,
        };
        let empty: Vec<db::SchemaInfo> = Vec::new();
        let catalog = complete::Catalog {
            schemas: self.sources.get(c.source).map_or(&empty[..], |ds| &ds.schemas[..]),
            default_schema: self.sources.get(c.source).and_then(|ds| {
                // SQL Server's names resolve in dbo first.
                if flavor == complete::Flavor::Mssql && ds.schemas.iter().any(|s| s.name == "dbo") {
                    Some("dbo".to_string())
                } else {
                    ds.default_schema()
                }
            }),
            flavor,
        };
        let len_before = c.text.len();
        let current = match &c.selection {
            Some(r) if r.end > r.start => None,
            _ => sql::statement_at(&c.text, c.caret),
        };
        let font = FontId::monospace(13.5);
        egui::Frame::NONE.fill(theme::EDITOR_BG).show(ui, |ui| {
            egui::ScrollArea::both().id_salt(("editor", idx)).auto_shrink([false, false]).show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let row_h = ui.ctx().fonts_mut(|f| f.row_height(&font));
                    let lines = c.text.split('\n').count().max(1);
                    let caret_line = c.text[..c.caret.min(c.text.len())].matches('\n').count();
                    let gutter_w = 48.0;
                    let (gr, _) = ui.allocate_exact_size(Vec2::new(gutter_w, row_h * lines as f32 + 8.0), Sense::hover());
                    for l in 0..lines {
                        let y = gr.min.y + 4.0 + row_h * (l as f32 + 0.5);
                        let col = if l == caret_line { theme::TEXT } else { theme::TEXT_DIM };
                        ui.painter().text(Pos2::new(gr.max.x - 14.0, y), Align2::RIGHT_CENTER, (l + 1).to_string(), FontId::monospace(12.0), col);
                    }
                    let font2 = font.clone();
                    let cur = current.clone();
                    let mut layouter = move |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap: f32| {
                        let mut job = sql::highlight(buf.as_str(), font2.clone(), cur.clone());
                        job.wrap.max_width = wrap;
                        ui.ctx().fonts_mut(|f| f.layout_job(job))
                    };
                    let out = egui::TextEdit::multiline(&mut c.text)
                        .id_salt(("console_text", idx))
                        .font(font.clone())
                        .code_editor()
                        .frame(egui::Frame::NONE)
                        .margin(Vec2::new(4.0, 4.0))
                        .desired_width(f32::INFINITY)
                        .desired_rows(24)
                        .lock_focus(true)
                        .layouter(&mut layouter)
                        .show(ui);
                    if let Some(cr) = out.cursor_range {
                        let r = cr.as_sorted_char_range();
                        let (a, b) = (char_to_byte(&c.text, r.start.0), char_to_byte(&c.text, r.end.0));
                        c.caret = char_to_byte(&c.text, cr.primary.index.0);
                        c.selection = if b > a { Some(a..b) } else { None };
                    }
                    let id = out.response.id;
                    c.editor_id = Some(id);
                    Self::update_completion(c, &catalog, explicit, out.response.changed(), c.text.len() > len_before);
                    let has_focus = ctx.memory(|m| m.has_focus(id));
                    let over_popup = c.popup.as_ref().and_then(|p| p.rect).zip(ctx.pointer_hover_pos()).map_or(false, |(r, pos)| r.contains(pos));
                    if !has_focus && !over_popup {
                        c.popup = None;
                    }
                    if let Some(p) = c.popup.as_mut() {
                        let start_char = c.text[..p.comp.start.min(c.text.len())].chars().count();
                        let at = out.galley.pos_from_cursor(egui::text::CCursor::new(start_char));
                        let pos = out.galley_pos + at.left_bottom().to_vec2() + Vec2::new(-6.0, 2.0);
                        if let Some(k) = Self::completion_list(&ctx, idx, p, pos) {
                            Self::accept_completion(c, k, &ctx);
                            ctx.memory_mut(|m| m.request_focus(id));
                        }
                    }
                });
            });
        });
        if run {
            self.run_console(idx);
        }
    }

    /// Open, refresh or close the completion list after the editor changed.
    fn update_completion(c: &mut Console, catalog: &complete::Catalog, explicit: bool, changed: bool, grew: bool) {
        if c.selection.is_some() {
            c.popup = None;
            return;
        }
        let typed_name_char = c.text[..c.caret.min(c.text.len())]
            .chars()
            .next_back()
            .map_or(false, |ch| ch.is_alphanumeric() || matches!(ch, '_' | '.' | '"' | '[' | '`'));
        let refresh = explicit || (changed && (c.popup.is_some() || (grew && typed_name_char)));
        if refresh {
            // (Only a row picked with the arrow keys is kept; otherwise the best match is on top.)
            let previous = c.popup.as_ref().filter(|p| p.selected > 0).and_then(|p| p.comp.items.get(p.selected).map(|i| (p.comp.start, i.label.clone())));
            c.popup = complete::complete(&c.text, c.caret, catalog, explicit).map(|comp| {
                // Keep the highlighted name while the same word is being typed.
                let selected = previous
                    .filter(|(start, _)| *start == comp.start && !explicit)
                    .and_then(|(_, l)| comp.items.iter().position(|i| i.label == l))
                    .unwrap_or(0);
                CompletionPopup { comp, selected, scroll: true, rect: None }
            });
        } else if c.popup.as_ref().map_or(false, |p| p.comp.end != c.caret) {
            // The caret moved away (click or arrow keys).
            c.popup = None;
        }
    }

    /// Put completion `k` into the text and move the caret after it.
    fn accept_completion(c: &mut Console, k: usize, ctx: &egui::Context) {
        let Some(p) = c.popup.take() else { return };
        let Some(item) = p.comp.items.get(k) else { return };
        let (start, end) = (p.comp.start, p.comp.end);
        if end > c.text.len() || start > end || !c.text.is_char_boundary(start) || !c.text.is_char_boundary(end) {
            return;
        }
        c.text.replace_range(start..end, &item.insert);
        c.caret = start + item.insert.len();
        c.selection = None;
        if let Some(id) = c.editor_id {
            let ci = c.text[..c.caret].chars().count();
            let mut st = egui::widgets::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
            st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(ci))));
            st.store(ctx, id);
        }
        ctx.request_repaint();
    }

    /// Draw the completion list at `pos`; returns the row that was clicked.
    fn completion_list(ctx: &egui::Context, idx: usize, p: &mut CompletionPopup, pos: Pos2) -> Option<usize> {
        let mut clicked = None;
        let row_h = 21.0;
        let area = egui::Area::new(egui::Id::unique(("completion", idx))).order(egui::Order::Foreground).fixed_pos(pos).fade_in(false).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).fill(theme::PANEL_BG).stroke(Stroke::new(1.0, theme::HOVER)).inner_margin(egui::Margin::same(3)).show(ui, |ui| {
                ui.set_width(380.0);
                egui::ScrollArea::vertical().max_height(row_h * 10.0).auto_shrink([false, true]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for (i, it) in p.comp.items.iter().enumerate() {
                        let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), Sense::click());
                        let painter = ui.painter();
                        if i == p.selected {
                            painter.rect_filled(rect, 3.0, theme::ROW_SELECTED);
                        } else if resp.hovered() {
                            painter.rect_filled(rect, 3.0, theme::HOVER);
                        }
                        let (icon, color) = match it.kind {
                            complete::ItemKind::Column => ("▪", theme::ICON_COLUMN),
                            complete::ItemKind::Table => ("▦", theme::ICON_TABLE),
                            complete::ItemKind::View => ("◫", theme::ICON_VIEW),
                            complete::ItemKind::Schema => ("▤", theme::ICON_DB),
                            complete::ItemKind::Alias => ("≡", theme::ICON_TABLE),
                            complete::ItemKind::Keyword => ("◇", theme::TEXT_DIM),
                        };
                        let y = rect.center().y;
                        painter.text(Pos2::new(rect.min.x + 11.0, y), Align2::CENTER_CENTER, icon, FontId::proportional(12.0), color);
                        let label_color = if it.kind == complete::ItemKind::Keyword { sql::PALETTE.keyword } else { theme::TEXT_BRIGHT };
                        let g = painter.text(Pos2::new(rect.min.x + 24.0, y), Align2::LEFT_CENTER, &it.label, FontId::monospace(13.0), label_color);
                        if !it.detail.is_empty() {
                            let room = rect.max.x - 8.0 - (g.max.x + 16.0);
                            let mut detail = it.detail.clone();
                            // Keep the type/table hint inside the row.
                            while detail.chars().count() > 3 && detail.chars().count() as f32 * 7.0 > room {
                                detail.pop();
                            }
                            if detail.len() < it.detail.len() {
                                detail.pop();
                                detail.push('…');
                            }
                            if room > 20.0 {
                                painter.text(Pos2::new(rect.max.x - 8.0, y), Align2::RIGHT_CENTER, detail, FontId::proportional(12.0), theme::TEXT_DIM);
                            }
                        }
                        if i == p.selected && p.scroll {
                            resp.scroll_to_me(None);
                        }
                        if resp.clicked() {
                            clicked = Some(i);
                        }
                    }
                });
                ui.label(RichText::new("⏎ or Tab to insert · Esc to close").color(theme::TEXT_DIM).size(11.0));
            });
        });
        p.scroll = false;
        p.rect = Some(area.response.rect);
        clicked
    }

    fn results_panel(&mut self, ui: &mut egui::Ui, idx: usize) {
        let mut action = (GridAction::None, 0usize);
        let mut export: Option<usize> = None;
        let mut copy: Option<String> = None;
        let Some(Tab::Console(c)) = self.tabs.get_mut(idx) else { return };
        let output = &self.output;
        egui::Frame::NONE.fill(theme::PANEL_BG).inner_margin(egui::Margin::symmetric(6, 2)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                ui.label(RichText::new("Services").strong().color(theme::TEXT_BRIGHT));
                ui.add_space(10.0);
                let sel = |ui: &mut egui::Ui, on: bool, text: &str| {
                    let t = RichText::new(text).color(if on { theme::TEXT_BRIGHT } else { theme::TEXT }).size(12.5);
                    ui.add(egui::Button::new(t).selected(on).frame_when_inactive(false).min_size(Vec2::new(0.0, 24.0)))
                };
                if sel(ui, c.shown_result.is_none(), "Output").clicked() {
                    c.shown_result = None;
                }
                for (i, r) in c.results.iter().enumerate() {
                    if sel(ui, c.shown_result == Some(i), &format!("▦ {}", r.title)).clicked() {
                        c.shown_result = Some(i);
                    }
                }
            });
        });
        ui.painter().hline(ui.max_rect().x_range(), ui.cursor().min.y, Stroke::new(1.0, theme::BORDER));
        match c.shown_result {
            None => {
                egui::Frame::NONE.fill(theme::EDITOR_BG).inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
                    egui::ScrollArea::both().id_salt("output").stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
                        for l in output.iter() {
                            let color = match l.kind {
                                LogKind::Query => crate::sql::PALETTE.text,
                                LogKind::Info => theme::TEXT_DIM,
                                LogKind::Error => theme::ERROR,
                            };
                            ui.label(RichText::new(&l.text).monospace().color(color));
                        }
                    });
                });
            }
            Some(ri) => {
                let Some(r) = c.results.get_mut(ri) else { return };
                egui::Frame::NONE.fill(theme::PANEL_BG).inner_margin(egui::Margin::symmetric(6, 2)).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let a = r.grid.toolbar(ui);
                        action = (a, ri);
                        ui.separator();
                        if theme::icon_button(ui, "⇩", true, "Export Data (CSV)").clicked() {
                            export = Some(ri);
                        }
                        if theme::icon_button(ui, "⧉", r.grid.selected.is_some(), "Copy value").clicked() {
                            copy = r.grid.selected_value();
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(format!("{} columns", r.grid.page.columns.len())).color(theme::TEXT_DIM).size(12.0));
                        });
                    });
                });
                r.grid.show(ui, false);
                if ui.input(|i| i.modifiers.command && i.key_pressed(Key::C)) && r.grid.selected.is_some() && !ui.ctx().egui_wants_keyboard_input() {
                    copy = r.grid.selected_value();
                }
            }
        }
        if let Some(t) = copy {
            ui.ctx().copy_text(t);
            self.status = "Copied".into();
        }
        if action.0 != GridAction::None {
            self.page_result(idx, action.1, action.0);
        }
        if let Some(ri) = export {
            self.export_result(idx, ri);
        }
    }

    fn export_result(&mut self, idx: usize, ri: usize) {
        let Some(Tab::Console(c)) = self.tabs.get(idx) else { return };
        let Some(r) = c.results.get(ri) else { return };
        let Some(path) = rfd::FileDialog::new().set_file_name(format!("{}.csv", r.title)).add_filter("CSV", &["csv"]).save_file() else { return };
        let ds = &self.sources[r.source];
        let msg = match ds.conn.run(&r.sql, 0, 0, false) {
            Ok(Outcome::Rows(all)) => match std::fs::write(&path, Grid::to_csv(&all.columns, &all.rows)) {
                Ok(()) => format!("Exported {} rows to {}", all.rows.len(), path.display()),
                Err(e) => format!("Export failed: {e}"),
            },
            Ok(_) => "Nothing to export".into(),
            Err(e) => format!("Export failed: {e}"),
        };
        self.log(LogKind::Info, format!("[{}] {msg}", now_stamp()));
        self.status = msg;
    }

    fn table_view(&mut self, ui: &mut egui::Ui, idx: usize) {
        let mut reload = false;
        let mut submit = false;
        let mut act = GridAction::None;
        let mut copy = None;
        let Some(Tab::Table(t)) = self.tabs.get_mut(idx) else { return };
        let conn_sql = Self::table_sql(t, None);
        egui::Frame::NONE.fill(theme::PANEL_BG).inner_margin(egui::Margin::symmetric(6, 3)).show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(g) = t.grid.as_mut() {
                    act = g.toolbar(ui);
                    ui.separator();
                    if theme::icon_button(ui, "⟳", true, "Reload Page").clicked() {
                        reload = true;
                    }
                    let ed = t.editable;
                    if theme::icon_button(ui, "＋", ed, "Add Row").clicked() {
                        g.new_rows += 1;
                        g.selected = Some((g.row_count() - 1, 0));
                    }
                    let sel_row = g.selected.map(|s| s.0);
                    if theme::icon_button(ui, "－", ed && sel_row.is_some(), "Delete Row").clicked() {
                        if let Some(r) = sel_row {
                            if r >= g.page.rows.len() {
                                g.new_rows = g.new_rows.saturating_sub(1);
                                g.selected = None;
                            } else if !g.deleted.remove(&r) {
                                g.deleted.insert(r);
                            }
                        }
                    }
                    if theme::icon_button(ui, "∅", ed && g.selected.is_some(), "Set NULL").clicked() {
                        if let Some(cell) = g.selected {
                            g.edits.insert(cell, NULL_MARK.to_string());
                        }
                    }
                    if theme::icon_button(ui, "↶", g.has_changes(), "Revert Selected").clicked() {
                        g.revert();
                    }
                    let sub = ui.add_enabled(g.has_changes(), egui::Button::new(RichText::new("Submit").color(theme::TEXT_BRIGHT).size(12.5)));
                    if sub.on_hover_text("Submit changes (⌘⏎)").clicked() {
                        submit = true;
                    }
                    if theme::icon_button(ui, "⧉", g.selected.is_some(), "Copy value").clicked() {
                        copy = g.selected_value();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !ed {
                            ui.label(RichText::new("read-only").color(theme::TEXT_DIM).size(12.0));
                        } else if g.has_changes() {
                            ui.label(RichText::new("pending changes").color(theme::ICON_COLUMN).size(12.0));
                        }
                    });
                }
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("WHERE").monospace().color(sql::PALETTE.keyword));
                let w = (ui.available_width() / 2.0 - 60.0).max(80.0);
                let r1 = ui.add(egui::TextEdit::singleline(&mut t.where_text).font(FontId::monospace(12.5)).desired_width(w).hint_text("filter, e.g. price > 10"));
                ui.label(RichText::new("ORDER BY").monospace().color(sql::PALETTE.keyword));
                let r2 = ui.add(egui::TextEdit::singleline(&mut t.order_text).font(FontId::monospace(12.5)).desired_width(f32::INFINITY).hint_text("e.g. id desc"));
                if (r1.lost_focus() || r2.lost_focus()) && ui.input(|i| i.key_pressed(Key::Enter)) {
                    reload = true;
                }
            });
        });
        if let Some(e) = &t.error {
            ui.add_space(6.0);
            ui.label(RichText::new(e.as_str()).color(theme::ERROR).monospace());
        }
        let editable = t.editable;
        if let Some(g) = t.grid.as_mut() {
            g.show(ui, editable);
        }
        if let Some(v) = copy {
            ui.ctx().copy_text(v);
        }
        if submit {
            self.submit_table(idx);
        } else if reload {
            self.load_table(idx, 0);
        } else if act != GridAction::None {
            let Some(Tab::Table(t)) = self.tabs.get_mut(idx) else { return };
            let ds = &self.sources[t.source];
            if let Some(g) = t.grid.as_mut() {
                if let Some(skip) = Self::paging_skip(&ds.conn, &conn_sql, g, act) {
                    self.load_table(idx, skip);
                }
            }
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.show_add {
            let mut open = true;
            let mut ok = false;
            let mut test = false;
            let title = if self.add_editing.is_some() { "Edit Data Source" } else { "Data Sources and Drivers" };
            egui::Window::new(title).id(egui::Id::unique("data_source_dialog")).open(&mut open).collapsible(false).resizable(false).default_width(460.0).anchor(Align2::CENTER_CENTER, Vec2::ZERO).show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Driver:");
                    let before = self.add_driver;
                    ui.selectable_value(&mut self.add_driver, Driver::Sqlite, RichText::new("◆ SQLite").color(theme::ICON_DB));
                    ui.selectable_value(&mut self.add_driver, Driver::Postgres, RichText::new("◆ PostgreSQL").color(theme::ICON_PG));
                    ui.selectable_value(&mut self.add_driver, Driver::ClickHouse, RichText::new("◆ ClickHouse").color(theme::ICON_CH));
                    ui.selectable_value(&mut self.add_driver, Driver::Mssql, RichText::new("◆ SQL Server").color(theme::ICON_MS));
                    if before != self.add_driver {
                        self.add_msg = None;
                    }
                });
                ui.add_space(6.0);
                match self.add_driver {
                    Driver::Sqlite => {
                        egui::Grid::new("add_ds").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                            ui.label("Name:");
                            ui.add(egui::TextEdit::singleline(&mut self.add_name).hint_text("file name").desired_width(320.0));
                            ui.end_row();
                            ui.label("File:");
                            ui.horizontal(|ui| {
                                ui.add(egui::TextEdit::singleline(&mut self.add_path).hint_text("/path/to/database.sqlite").desired_width(290.0));
                                if ui.button("…").on_hover_text("Choose a file").clicked() {
                                    if let Some(p) = rfd::FileDialog::new().add_filter("SQLite", &["sqlite", "sqlite3", "db", "db3"]).add_filter("All files", &["*"]).pick_file() {
                                        self.add_path = p.display().to_string();
                                    }
                                }
                            });
                            ui.end_row();
                        });
                        ui.label(RichText::new("A new, empty database is created if the file doesn't exist.").color(theme::TEXT_DIM).size(12.0));
                    }
                    Driver::Postgres => {
                        egui::Grid::new("add_pg").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                            ui.label("Name:");
                            ui.add(egui::TextEdit::singleline(&mut self.add_name).hint_text(self.add_pg.label()).desired_width(320.0));
                            ui.end_row();
                            ui.label("Host:");
                            ui.horizontal(|ui| {
                                ui.add(egui::TextEdit::singleline(&mut self.add_pg.host).desired_width(200.0));
                                ui.label("Port:");
                                ui.add(egui::TextEdit::singleline(&mut self.add_port).desired_width(64.0));
                            });
                            ui.end_row();
                            ui.label("User:");
                            ui.add(egui::TextEdit::singleline(&mut self.add_pg.user).desired_width(320.0));
                            ui.end_row();
                            ui.label("Password:");
                            ui.add(egui::TextEdit::singleline(&mut self.add_pg.password).password(true).desired_width(320.0));
                            ui.end_row();
                            ui.label("Database:");
                            ui.add(egui::TextEdit::singleline(&mut self.add_pg.database).desired_width(320.0));
                            ui.end_row();
                            ui.label("SSL:");
                            egui::ComboBox::from_id_salt("pg_ssl").selected_text(self.add_pg.ssl.clone()).show_ui(ui, |ui| {
                                for m in ["prefer", "require", "disable"] {
                                    ui.selectable_value(&mut self.add_pg.ssl, m.to_string(), m);
                                }
                            });
                            ui.end_row();
                            ui.label("URL:");
                            let url = ui.add(egui::TextEdit::singleline(&mut self.add_url).hint_text("postgres://user:password@host:5432/database").desired_width(320.0));
                            if url.changed() && !self.add_url.trim().is_empty() {
                                match PgSettings::from_url(self.add_url.trim()) {
                                    Ok(s) => {
                                        self.add_port = s.port.to_string();
                                        self.add_pg = s;
                                        self.add_msg = None;
                                    }
                                    Err(e) => self.add_msg = Some((false, e)),
                                }
                            }
                            ui.end_row();
                        });
                        ui.label(RichText::new("Paste a connection URL to fill the fields.").color(theme::TEXT_DIM).size(12.0));
                    }
                    Driver::ClickHouse => {
                        egui::Grid::new("add_ch").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                            ui.label("Name:");
                            ui.add(egui::TextEdit::singleline(&mut self.add_name).hint_text(self.add_ch.label()).desired_width(320.0));
                            ui.end_row();
                            ui.label("Host:");
                            ui.horizontal(|ui| {
                                ui.add(egui::TextEdit::singleline(&mut self.add_ch.host).desired_width(200.0));
                                ui.label("Port:");
                                ui.add(egui::TextEdit::singleline(&mut self.add_ch_port).desired_width(64.0));
                            });
                            ui.end_row();
                            ui.label("User:");
                            ui.add(egui::TextEdit::singleline(&mut self.add_ch.user).desired_width(320.0));
                            ui.end_row();
                            ui.label("Password:");
                            ui.add(egui::TextEdit::singleline(&mut self.add_ch.password).password(true).desired_width(320.0));
                            ui.end_row();
                            ui.label("Database:");
                            ui.add(egui::TextEdit::singleline(&mut self.add_ch.database).desired_width(320.0));
                            ui.end_row();
                            ui.label("HTTPS:");
                            if ui.checkbox(&mut self.add_ch.https, "Use HTTPS (usually port 8443)").changed() {
                                if self.add_ch.https && self.add_ch_port.trim() == "8123" {
                                    self.add_ch_port = "8443".into();
                                } else if !self.add_ch.https && self.add_ch_port.trim() == "8443" {
                                    self.add_ch_port = "8123".into();
                                }
                            }
                            ui.end_row();
                            ui.label("URL:");
                            let url = ui.add(egui::TextEdit::singleline(&mut self.add_url).hint_text("clickhouse://user:password@host:8123/database").desired_width(320.0));
                            if url.changed() && !self.add_url.trim().is_empty() {
                                match ChSettings::from_url(self.add_url.trim()) {
                                    Ok(s) => {
                                        self.add_ch_port = s.port.to_string();
                                        self.add_ch = s;
                                        self.add_msg = None;
                                    }
                                    Err(e) => self.add_msg = Some((false, e)),
                                }
                            }
                            ui.end_row();
                        });
                        ui.label(RichText::new("Connects over ClickHouse's HTTP interface. Table data is read-only in the grid.").color(theme::TEXT_DIM).size(12.0));
                    }
                    Driver::Mssql => {
                        egui::Grid::new("add_ms").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                            ui.label("Name:");
                            ui.add(egui::TextEdit::singleline(&mut self.add_name).hint_text(self.add_ms.label()).desired_width(320.0));
                            ui.end_row();
                            ui.label("Host:");
                            ui.horizontal(|ui| {
                                ui.add(egui::TextEdit::singleline(&mut self.add_ms.host).desired_width(200.0));
                                ui.label("Port:");
                                ui.add(egui::TextEdit::singleline(&mut self.add_ms_port).desired_width(64.0));
                            });
                            ui.end_row();
                            ui.label("Authentication:");
                            ui.horizontal(|ui| {
                                ui.selectable_value(&mut self.add_ms.windows_auth, false, "SQL Server");
                                ui.selectable_value(&mut self.add_ms.windows_auth, true, "Windows (NTLM)");
                            });
                            ui.end_row();
                            ui.label("User:");
                            let hint = if self.add_ms.windows_auth { "DOMAIN\\user" } else { "sa" };
                            ui.add(egui::TextEdit::singleline(&mut self.add_ms.user).hint_text(hint).desired_width(320.0));
                            ui.end_row();
                            ui.label("Password:");
                            ui.add(egui::TextEdit::singleline(&mut self.add_ms.password).password(true).desired_width(320.0));
                            ui.end_row();
                            ui.label("Database:");
                            ui.add(egui::TextEdit::singleline(&mut self.add_ms.database).desired_width(320.0));
                            ui.end_row();
                            ui.label("Encryption:");
                            ui.horizontal(|ui| {
                                egui::ComboBox::from_id_salt("ms_encrypt").selected_text(self.add_ms.encrypt.clone()).show_ui(ui, |ui| {
                                    for m in ["required", "on", "off"] {
                                        ui.selectable_value(&mut self.add_ms.encrypt, m.to_string(), m);
                                    }
                                });
                                ui.checkbox(&mut self.add_ms.trust_cert, "Trust server certificate");
                            });
                            ui.end_row();
                            ui.label("URL:");
                            let url = ui.add(egui::TextEdit::singleline(&mut self.add_url).hint_text("sqlserver://user:password@host:1433/database").desired_width(320.0));
                            if url.changed() && !self.add_url.trim().is_empty() {
                                match MsSettings::from_url(self.add_url.trim()) {
                                    Ok(s) => {
                                        self.add_ms_port = s.port.to_string();
                                        self.add_ms = s;
                                        self.add_msg = None;
                                    }
                                    Err(e) => self.add_msg = Some((false, e)),
                                }
                            }
                            ui.end_row();
                        });
                        ui.label(RichText::new("Shows the schemas of the chosen database. JDBC links (jdbc:sqlserver://…) can be pasted too.").color(theme::TEXT_DIM).size(12.0));
                    }
                }
                ui.add_space(8.0);
                ui.checkbox(&mut self.add_save, "Save connection").on_hover_text("Keep this data source in the Database Explorer after restarting");
                if self.add_driver != Driver::Sqlite {
                    ui.add_enabled_ui(self.add_save, |ui| {
                        ui.checkbox(&mut self.add_save_password, "Save password in the system keychain").on_hover_text(
                            "The password is stored by the operating system (Keychain on macOS, Credential Manager on Windows, Secret Service on Linux), never in Rowcraft's settings file",
                        );
                    });
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Test Connection").clicked() {
                        test = true;
                    }
                    if let Some((good, m)) = &self.add_msg {
                        ui.label(RichText::new(m).color(if *good { theme::RUN_GREEN } else { theme::ERROR }));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Cancel").clicked() {
                            self.show_add = false;
                        }
                        if ui.add(egui::Button::new(RichText::new("OK").color(Color32::WHITE)).fill(theme::ACCENT)).clicked() {
                            ok = true;
                        }
                    });
                });
            });
            if test {
                self.add_msg = Some(match self.add_driver {
                    Driver::Sqlite => {
                        let p = PathBuf::from(self.add_path.trim());
                        if self.add_path.trim().is_empty() {
                            (false, "Choose a database file".into())
                        } else if !p.exists() {
                            (true, "File doesn't exist yet; it will be created".into())
                        } else {
                            match rusqlite::Connection::open_with_flags(&p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                                .and_then(|c| c.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)))
                            {
                                Ok(_) => (true, format!("Succeeded · SQLite {}", rusqlite::version())),
                                Err(e) => (false, e.to_string()),
                            }
                        }
                    }
                    Driver::Postgres => match self.dialog_pg_settings().and_then(|s| s.connect()) {
                        Ok(client) => {
                            let conn = db::Conn::Postgres { client: std::cell::RefCell::new(client), in_tx: std::cell::Cell::new(false) };
                            (true, format!("Succeeded · {}", conn.server_version()))
                        }
                        Err(e) => (false, e),
                    },
                    Driver::ClickHouse => match self.dialog_ch_settings().and_then(crate::clickhouse::ChClient::connect) {
                        Ok(c) => (true, format!("Succeeded · ClickHouse {}", c.version().unwrap_or_default())),
                        Err(e) => (false, e),
                    },
                    Driver::Mssql => match self.dialog_ms_settings().and_then(crate::mssql::MsConn::connect) {
                        Ok(c) => (true, format!("Succeeded · {}", c.version())),
                        Err(e) => (false, e),
                    },
                });
            }
            if ok {
                self.add_source_from_dialog();
            }
            if !open {
                self.show_add = false;
            }
        }
        if self.show_history {
            let mut open = true;
            let mut pick: Option<String> = None;
            egui::Window::new("Query History").open(&mut open).default_size([560.0, 380.0]).show(ctx, |ui| {
                ui.add(egui::TextEdit::singleline(&mut self.history_filter).hint_text("Search").desired_width(f32::INFINITY));
                ui.add_space(4.0);
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    let f = self.history_filter.to_lowercase();
                    let mut any = false;
                    for h in self.history.iter().rev().filter(|h| f.is_empty() || h.sql.to_lowercase().contains(&f)) {
                        any = true;
                        let resp = ui.add(egui::Button::new(RichText::new(h.sql.lines().collect::<Vec<_>>().join(" ")).monospace().color(theme::TEXT)).frame(false).truncate());
                        ui.label(RichText::new(format!("{} · {}", h.when, h.source)).color(theme::TEXT_DIM).size(11.0));
                        ui.add_space(2.0);
                        if resp.on_hover_text("Insert into the console").clicked() {
                            pick = Some(h.sql.clone());
                        }
                    }
                    if !any {
                        ui.label(RichText::new("No queries yet").color(theme::TEXT_DIM));
                    }
                });
            });
            if let Some(s) = pick {
                self.apply(Action::InsertIntoConsole(format!("{s};")), ctx);
            }
            if !open {
                self.show_history = false;
            }
        }
    }

    fn apply(&mut self, a: Action, ctx: &egui::Context) {
        match a {
            Action::OpenTable(s, schema, t) => self.open_table(s, schema, t),
            Action::NewConsole(s) => self.new_console(s, String::new()),
            Action::RefreshSource(s) => {
                let r = self.sources[s].refresh();
                self.status = match r {
                    Ok(()) => format!("{} refreshed", self.sources[s].name),
                    Err(e) => e,
                };
            }
            Action::RemoveSource(s) => {
                let saved = self.sources[s].saved_id.is_some();
                self.remove_source(s);
                if saved {
                    self.status = "Disconnected · the connection stays saved".into();
                }
            }
            Action::ConnectSaved(id) => self.connect_saved(&id),
            Action::EditSaved(id) => self.edit_saved(&id),
            Action::ForgetSaved(id) => self.forget_saved(&id),
            Action::Copy(t) => {
                ctx.copy_text(t);
                self.status = "Copied".into();
            }
            Action::InsertIntoConsole(text) => {
                if !matches!(self.tabs.get(self.active), Some(Tab::Console(_))) {
                    let s = self.tabs.get(self.active).map(|t| t.source()).unwrap_or(0);
                    if self.sources.is_empty() {
                        return;
                    }
                    self.new_console(s, String::new());
                }
                if let Some(Tab::Console(c)) = self.tabs.get_mut(self.active) {
                    if !c.text.is_empty() && !c.text.ends_with('\n') {
                        c.text.push('\n');
                    }
                    c.text.push_str(&text);
                    c.caret = c.text.len();
                }
            }
        }
    }

    fn screenshot_step(&mut self, ctx: &egui::Context) {
        let Some(path) = self.screenshot.clone() else { return };
        self.frame += 1;
        ctx.request_repaint();
        if self.shot_done.load(Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        // ROWCRAFT_SCREENSHOT_TYPE types into the console before the picture, one
        // character per frame (⏎ Enter, ⇥ Tab, ↓ ↑ arrows, ⌃ Ctrl+Space, ⎋ Esc), so
        // editor behaviour such as code completion can be checked in a screenshot.
        if let (Ok(script), Some(Tab::Console(c))) = (std::env::var("ROWCRAFT_SCREENSHOT_TYPE"), self.tabs.get(self.active)) {
            if let Some(id) = c.editor_id {
                if self.frame == 30 {
                    ctx.memory_mut(|m| m.request_focus(id));
                    let mut st = egui::widgets::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
                    st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(c.text.chars().count()))));
                    st.store(ctx, id);
                }
                if let Some(ch) = (self.frame as usize).checked_sub(40).and_then(|n| script.chars().nth(n)) {
                    let key = |key: Key, modifiers: Modifiers| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
                    let ev = match ch {
                        '⏎' => key(Key::Enter, Modifiers::NONE),
                        '⇥' => key(Key::Tab, Modifiers::NONE),
                        '↓' => key(Key::ArrowDown, Modifiers::NONE),
                        '↑' => key(Key::ArrowUp, Modifiers::NONE),
                        '⎋' => key(Key::Escape, Modifiers::NONE),
                        '⌃' => key(Key::Space, Modifiers::CTRL),
                        _ => egui::Event::Text(ch.to_string()),
                    };
                    ctx.input_mut(|i| i.events.push(ev));
                }
            }
        }
        if self.frame == SCREENSHOT_FRAME {
            let done = self.shot_done.clone();
            ctx.request_screenshot(move |img| {
                let [w, h] = img.resolution();
                let mut bytes = Vec::with_capacity(w * h * 4);
                for p in img.pixels() {
                    let [r, g, b, _] = p.to_array();
                    bytes.extend_from_slice(&[r, g, b, 255]);
                }
                if let Some(parent) = path.parent() {
                    if !parent.as_os_str().is_empty() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                }
                let saved = image::RgbaImage::from_raw(w as u32, h as u32, bytes).map(|im| im.save(&path));
                match saved {
                    Some(Ok(())) => {}
                    Some(Err(e)) => {
                        eprintln!("Could not save {}: {e}", path.display());
                        EXIT_CODE.store(1, Ordering::SeqCst);
                    }
                    None => {
                        eprintln!("Could not build the picture");
                        EXIT_CODE.store(1, Ordering::SeqCst);
                    }
                }
                done.store(true, Ordering::SeqCst);
            });
        }
        if self.frame > SCREENSHOT_FRAME + 600 {
            eprintln!("The screenshot never arrived");
            EXIT_CODE.store(1, Ordering::SeqCst);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

impl eframe::App for RowcraftApp {
    /// A downloaded update is installed once Rowcraft has quit.
    fn on_exit(&mut self) {
        if let Some(st) = self.staged.take() {
            if let Err(e) = install::apply(&st, self.relaunch) {
                eprintln!("{e}");
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.screenshot_step(&ctx);
        self.poll_update();
        self.shortcuts(&ctx);
        let mut actions = Vec::new();

        self.top_bar(ui);
        self.status_bar(ui);
        self.explorer(ui, &mut actions);

        let is_console = matches!(self.tabs.get(self.active), Some(Tab::Console(_)));
        if is_console {
            let idx = self.active;
            egui::Panel::bottom("results")
                .resizable(true)
                .default_size(300.0)
                .min_size(120.0)
                .frame(egui::Frame::NONE.fill(theme::EDITOR_BG))
                .show(ui, |ui| {
                    self.results_panel(ui, idx);
                });
        }

        egui::CentralPanel::no_frame().show(ui, |ui| {
            ui.painter().rect_filled(ui.max_rect(), 0.0, theme::EDITOR_BG);
            egui::Frame::NONE.fill(theme::PANEL_BG).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                self.tab_strip(ui, &mut actions);
            });
            let idx = self.active;
            match self.tabs.get(idx) {
                Some(Tab::Console(_)) => self.console_editor(ui, idx),
                Some(Tab::Table(_)) => self.table_view(ui, idx),
                None => {
                    ui.add_space(ui.available_height() / 2.0 - 30.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("No files are open").size(15.0).color(theme::TEXT_DIM));
                        ui.label(RichText::new("New Query Console  ⌘⇧L").color(theme::TEXT_DIM));
                        ui.label(RichText::new("Query History  ⌘E").color(theme::TEXT_DIM));
                    });
                }
            }
        });

        self.dialogs(&ctx);
        self.update_dialog(&ctx);
        for a in actions {
            self.apply(a, &ctx);
        }
    }
}
