//! Rowcraft — a database IDE in Rust: Database Explorer, SQL consoles, paged
//! result grids, table data editing, transactions, query history and CSV export
//! (SQLite files, PostgreSQL, ClickHouse and SQL Server).

// Release builds on Windows open no console window next to the app.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod clickhouse;
mod complete;
mod db;
mod grid;
mod install;
mod mssql;
mod sql;
mod store;
mod theme;
mod update;

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "Usage: rowcraft [--screenshot <file.png>] [database ...]

Opens each database as a data source: a SQLite file path, or a PostgreSQL
URL such as postgres://user:password@host:5432/dbname?sslmode=require, or
a ClickHouse URL such as clickhouse://user:password@host:8123/database
(port 8443 or ?secure=true uses HTTPS), or a SQL Server URL such as
sqlserver://user:password@host:1433/database?trustServerCertificate=true
(jdbc:sqlserver://host:1433;databaseName=…;user=…;password=… also works).
With none, saved connections are listed (or a sample in-memory database is
opened when nothing is saved). Saved connection details are kept in the
settings folder (ROWCRAFT_CONFIG_DIR overrides it) and passwords only in the
system keychain. Once a day Rowcraft asks GitHub whether a newer release is
out; set ROWCRAFT_NO_UPDATE_CHECK=1 to turn that off.

Options:
  --screenshot <file.png>  draw about 120 frames, save the window as PNG, exit
  -h, --help               show this help
  -v, --version            show the version";

fn main() -> ExitCode {
    let mut screenshot: Option<PathBuf> = None;
    let mut files: Vec<PathBuf> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "-v" | "--version" => {
                println!("Rowcraft {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--screenshot" => match args.next() {
                Some(p) => screenshot = Some(PathBuf::from(p)),
                None => {
                    eprintln!("--screenshot needs a file name");
                    return ExitCode::from(1);
                }
            },
            s if s.starts_with("--screenshot=") => screenshot = Some(PathBuf::from(&s["--screenshot=".len()..])),
            s if s.starts_with('-') && s.len() > 1 => {
                eprintln!("Unknown option: {s}\n\n{USAGE}");
                return ExitCode::from(1);
            }
            _ => files.push(PathBuf::from(a)),
        }
    }

    let shot_mode = screenshot.is_some();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Rowcraft")
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([720.0, 480.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png")) {
        viewport = viewport.with_icon(icon);
    }
    if shot_mode {
        viewport = viewport.with_active(false);
        #[cfg(target_os = "windows")]
        {
            viewport = viewport.with_window_level(egui::WindowLevel::AlwaysOnBottom);
        }
    }
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut options = eframe::NativeOptions { viewport, ..Default::default() };
    #[cfg(target_os = "macos")]
    if shot_mode {
        options.event_loop_builder = Some(Box::new(|builder| {
            use winit::platform::macos::EventLoopBuilderExtMacOS;
            builder.with_activate_ignoring_other_apps(false);
        }));
    }

    let result = eframe::run_native(
        "Rowcraft",
        options,
        Box::new(move |cc| Ok(Box::new(app::RowcraftApp::new(cc, files, screenshot)))),
    );
    match result {
        Ok(()) => ExitCode::from(app::exit_code()),
        Err(e) => {
            eprintln!("Could not open the window: {e}");
            ExitCode::from(1)
        }
    }
}
