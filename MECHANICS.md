# DataGrip rebuild — mechanics sheet

What the original is: `Contents/MacOS/datagrip` is JetBrains' Rust "xplat launcher"
(`xplat_launcher::main_lib`, function `__ZN14xplat_launcher8main_lib17h347f2bccf920bcd6E`
around 0x100059774). It looks for a Java runtime (product env var → user config →
bundled `jbr` → `JDK_HOME` → `JAVA_HOME`, string at 0x100070b97, referenced from
`DefaultLaunchConfiguration::new` 0x1000566f8), reads `bin/datagrip.vmoptions`
(0x100070ede), and starts the Java IDE. Every user-facing feature lives in the Java
plugins, so the values below come from those jars (class constants / bundle strings).

| Value | Number / rule | Source |
|---|---|---|
| Result page size | 500 rows | `DataGridSettings.DEFAULT_PAGE_SIZE = 500` (grid-core-plugin, intellij.grid.core.impl.jar) |
| Unlimited page size marker | -1 | `GridPagingModel.UNLIMITED_PAGE_SIZE` |
| Unset page size marker | -2 | `GridPagingModel.UNSET_PAGE_SIZE` |
| First row number shown | 1 | `DataGridSettings.getFirstRowIndex()` (2-byte body, constant); value 1 **estimated** from the "starting from" message |
| Run statement | statement under the caret, or the selection; shortcut of `Console.Execute.Multiline` (⌘⏎ on macOS) | `Console.Jdbc.Execute` → `RunQueryAction$Alt1`, plugin.xml line 1028 |
| Run selection as one statement | exactly the selected text | `Console.Jdbc.Execute.Selection` (plugin.xml line 1044) |
| Rows message | "{n} rows retrieved starting from {start} in {time}" / "1 row …" | `notification.content.choice.row.rows.retrieved.starting.from.in` (DatabaseBundle) |
| Empty result | "0 rows retrieved in {time}" | `notification.content.rows.retrieved.in` |
| Update message | "{n} rows affected in {time}" / "1 row affected …" | `notification.content.choice.row.rows.affected.in` |
| Other statements | "completed in {time}" | `completed.in` |
| Transaction modes | Auto (auto-commit) / Manual (commit button) | `transaction.mode.auto` / `transaction.mode.manual`, toolbar label "Tx: {0}" (`action.tx.text`) |
| New console name | "New Query Console" | `console.new.console` |
| Explorer name | "Database Explorer" | `settings.database.explorer` |
| Time format "{time}" | "N ms (execution: N ms, fetching: N ms)" | **estimated** (format string not found in the bundles searched) |
| NULL cell text | `<null>` | **estimated** |
| Sorting by header click | re-sorts the current page | **estimated** (original can sort on the server) |

SQL Server (added later, all **estimated** design choices): TDS on port 1433, the schemas
of the connected database are listed, a line holding only `GO` separates batches, table
grids edit rows by `%%physloc%%`, Manual mode opens `BEGIN TRANSACTION`, and a page is
capped on the server with `SET ROWCOUNT` (plain SELECTs only). Windows (NTLM) login works
only when the app runs on Windows.

Saved connections (added later, all **estimated** design choices): the data source dialog
has "Save connection" and "Save password in the system keychain" (both on by default).
Details go to `connections.json` in the user's settings folder (`ROWCRAFT_CONFIG_DIR`
overrides it), written atomically and readable only by the user; passwords are never
written there, only to the OS secure store (macOS Keychain, Windows Credential Manager,
Linux Secret Service) under service "Rowcraft". At startup saved SQLite files reopen; saved
servers are listed as "not connected" and connect on double-click. If the password wasn't
saved or connecting fails, the edit dialog opens. Screenshots ignore saved connections
unless `ROWCRAFT_CONFIG_DIR` is set.

Update checking (added later, all **estimated** design choices): at startup, at most once a
day, Rowcraft reads `https://api.github.com/repos/gcs-consulting/rowcraft/releases/latest`
(drafts and pre-releases are excluded by GitHub) and compares the tag (`v0.2.0` or `0.2.0`)
with `CARGO_PKG_VERSION`. The answer is cached in `update.json` in the settings folder. A
newer version shows "⬆ Update" in the toolbar; its dialog offers Install Update, Skip This
Version and Later. Install Update downloads the release's `.dmg` (macOS) or `.exe` (Windows)
to a temporary folder, checks it against the SHA-256 digest GitHub publishes for the asset,
and prepares it: on macOS the image is mounted and the new `Rowcraft.app` is copied next to
the running one and checked (signature, bundle id, version). It is installed when Rowcraft
quits ("Restart Now" also reopens it): a shell helper swaps the bundles on macOS, and the NSIS
setup runs with `/S /UPDATE /RELAUNCH` on Windows, waiting until `rowcraft.exe` is free.
Running from the disk image, a translocated copy or Linux falls back to opening the download. The ⟳ toolbar button checks on demand. `ROWCRAFT_NO_UPDATE_CHECK` turns the automatic
check off; screenshots never check.

Code completion (added later, all **estimated** design choices): the console offers
schema (ClickHouse: database), table/view and column names of its data source, the
statement's aliases and SQL keywords. It opens while a name is typed or after `.`, and
Ctrl+Space opens it anywhere. `alias.` / `table.` / `schema.table.` list that table's
columns, `schema.` its tables; after FROM/JOIN/INTO/UPDATE tables come first, in
SELECT/WHERE/ON/SET/… the columns of the statement's tables come first (with their
table when several are used). Matching ignores case: a name starting with the typed text
ranks first, then a name with a `_part` starting with it, then one containing it; up to
60 entries, 10 visible. ↑/↓ choose, Enter or Tab insert, Esc closes. Names that need it
are quoted the dialect's way ("…", […] for SQL Server, `…` for ClickHouse; PostgreSQL also
quotes names with capitals); keywords follow the case being typed. No suggestions inside
strings or comments.

Scope: this Rust version connects to SQLite files, PostgreSQL servers, ClickHouse
servers and SQL Server (the original uses Java JDBC drivers for dozens of engines). ClickHouse is reached
over its HTTP interface; its databases appear as schemas, its table grids are read-only
(no row address to edit by), and it has no Auto/Manual transaction choice — all
**estimated** design choices, not taken from the original.
