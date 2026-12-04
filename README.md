# Dolphin

Dolphin is a native Linux client for MySQL, MariaDB, PostgreSQL, and SQLite. Save connections,
browse schemas, write SQL across tabs, inspect or edit table data, and export
query results.

![SQL editor, connection colors, and results](docs/images/editor.png)

## Install

Dolphin SQL is packaged for x86-64 Linux. The packages use a Debian 12 build
baseline and expect a desktop with OpenGL drivers, X11 or Wayland, and a
Secret Service provider for system keyring storage.

- On Debian or Ubuntu, install the downloaded package with
  `sudo apt install ./dolphin-sql_0.1.0_amd64.deb`. Launch **Dolphin SQL** from
  your app menu or run `dolphin-sql`.
- For the AppImage, run `chmod +x Dolphin-SQL-0.1.0-x86_64.AppImage`, then
  `./Dolphin-SQL-0.1.0-x86_64.AppImage`. Use `--appimage-extract-and-run`
  on desktops without FUSE.

[GitHub releases](https://github.com/CiaranMccarthy1/Dolphin/releases) receive
packages for version tags. To build both packages locally, run `make package`
with Docker and BuildKit. The artifacts and checksums are in `target/dist/`.

## Run and test

Install the current stable Rust toolchain with `rustfmt` and `clippy`. Running the app requires a Wayland or X11 desktop with OpenGL support. On Debian/Ubuntu, install the build prerequisites with `sudo apt install build-essential pkg-config libgl1-mesa-dev libwayland-dev libxkbcommon-dev`.

```sh
cargo run --locked
cargo test --locked
make check
```

`make check` runs the same format, Clippy, test, and build commands as GitHub Actions. Set `RUST_LOG` to change the log filter, for example `RUST_LOG=dolphin=debug cargo run --locked`.

## Saved connections

Use **New connection** to select a database engine. For MySQL and MariaDB, enter the host, port, user, and optional default schema. For PostgreSQL, also enter the database name. For SQLite, browse to an existing database file or enter its path. Existing profiles open as MySQL/MariaDB. **Test connection** checks the current form and displays the latency or error. Use **Edit**, **Duplicate**, or **Delete** next to a saved connection to manage it.

Profiles live in `~/.config/dolphin/connections.toml` (or `$XDG_CONFIG_HOME/dolphin/connections.toml`). Passwords go to the desktop's Secret Service by default. When entering a password, you can explicitly select **Encrypted file** and choose a passphrase. Dolphin saves an age-encrypted file under `dolphin/passwords/` in your config directory. Enter its passphrase when testing a saved connection that uses this option. Leave the password field empty to retain an existing password, or select **Forget saved password** and save to clear it.

The default SSL mode, `PREFERRED`, uses TLS when the server supports it. MySQL and MariaDB offer additional TLS modes including `REQUIRED` and `VERIFY_IDENTITY`. PostgreSQL verifies the certificate and hostname whenever it uses TLS. Select `VERIFY_IDENTITY` to require TLS or `DISABLED` for a local development server without TLS.

### SSH tunnels

For MySQL, MariaDB, or PostgreSQL, turn on **Connect through a jump host** in the connection form. Keep **Host** and **Port** set to the database address as seen by the jump host. Enter the jump host, SSH port, and SSH user separately. Leave **SSH identity file** blank to use your SSH agent or default keys. Load a passphrase-protected key into your agent before connecting.

Dolphin uses the installed OpenSSH client. The jump host must already be trusted in OpenSSH's known-hosts files. Set up trust with OpenSSH after verifying the host fingerprint. Enter the actual SSH hostname in Dolphin. The connection form supplies the SSH settings directly. Database TLS still verifies the configured database hostname when identity verification is enabled.

**Test connection** opens a temporary tunnel. A connected session uses one tunnel for queries, edits, and query cancellation, and closes it on disconnect.

## Sessions

Double-click a saved connection name or choose **Connect**. Each connected
profile has its own session in the sidebar. Use **Cancel query** to interrupt
execution. Dolphin closes the connection if it cannot confirm server-side
cancellation. Idle sessions are pinged every five seconds. **Reconnect** starts
a fresh session without rerunning SQL.

The default row cap is 10,000. Set an app-wide cap in **Settings**, or override
it above a connection's results. **Use default cap** clears that override.
The bottom bar shows the active connection, schema, server version, elapsed
query time, and loaded or affected rows.
`RUST_LOG=dolphin::frames=debug cargo run --locked` logs frame timing while queries run.

## Test databases

With Docker and the Compose plugin, run `docker compose up --wait` (or `make db-up`). The servers listen on loopback and use the test credentials `dolphin` / `dolphin`.

| Service | Host | Port |
| --- | --- | --- |
| MySQL 8.4 | `127.0.0.1` | `3307` |
| MariaDB 11.4 | `127.0.0.1` | `3308` |
| PostgreSQL 18 | `127.0.0.1` | `5433` |

The MySQL and MariaDB `dolphin` schemas have seeded `departments`, `employees`, and `column_types` tables. The type fixture has a populated row and a row of NULL values, with additional `INET4`, `INET6`, and `UUID` columns on MariaDB.

```sh
docker compose exec -T mysql mysql --default-character-set=utf8mb4 -udolphin -pdolphin dolphin -e 'SELECT * FROM employees;'
docker compose exec -T mariadb mariadb --default-character-set=utf8mb4 -udolphin -pdolphin dolphin -e 'SELECT * FROM employees;'
cargo test --locked --test mysql_connection -- --ignored
cargo test --locked --test additional_backends -- --ignored
```

`docker compose down` stops the servers and preserves their data. Seed scripts run on first initialization. Use `docker compose down -v` to delete the development volumes when you want a fresh seed.

## Project docs

- [Architecture and adding a database backend](docs/ARCHITECTURE.md)
- [Manual Linux smoke checklist](docs/SMOKE_TEST.md)
- [Post-MVP roadmap](ROADMAP.md)

## Browse a schema

Open a saved connection, expand **Schemas** in the sidebar, then expand a schema
and an object group. The filter matches schema and object names as you type
without querying the server. Expand a table or view to fetch its columns.
Table row counts are estimates supplied by the server. **Refresh** reloads the
catalog and clears the column cache for that session.

Set `RUST_LOG=dolphin::catalog=debug` to see catalog and column fetches. The
Compose seed includes a view, routine, trigger, and disabled event for testing
the browser. Existing fixture volumes retain their original seed.

### ER diagrams

Choose **ER diagram** beside a schema in the browser. Drag the canvas to pan,
scroll to zoom, or use **Fit** to see the whole schema. Click a table to open
its inspector. Arrows point from the referencing table to the referenced table.
Each edge represents one foreign-key constraint. Hover its label to see the
column pairs, including each pair in a composite key. References outside the
schema show their qualified names. Use **Reload** to pick up external schema changes.

Diagrams support up to 256 tables, including referenced tables, and 2,000
foreign-key column pairs.

## SQL editor

Open a connection or choose **SQL editor** in the sidebar. Use **+ Tab** to open
another draft, choose **Rename tab** to name it, and use **Reopen tab** to
recover a closed draft. Each draft remembers its connection and default schema.
A blank schema uses the connection's current schema. Tabs on the same connection
share its server session.

| Shortcut | Action |
| --- | --- |
| Ctrl+, | Open Settings |
| Ctrl+Enter | Run the statement at the caret |
| Ctrl+Shift+Enter or F5 | Run the selection or script |
| Ctrl+Space | Open SQL completion |
| ↑ / ↓ | Choose a completion |
| Tab or Enter | Insert the selected completion |
| Esc | Close completion |
| Ctrl+F | Find in the editor |
| Ctrl+H | Find and replace |
| Ctrl+/ | Toggle line comments |
| Shift+Click | Extend a result row selection |

The editor splits scripts using the connection’s SQL dialect. MySQL and MariaDB support `DELIMITER` and use the default backslash escape rules. PostgreSQL supports dollar-quoted bodies. SQLite supports trigger bodies with embedded semicolons. A script stops on the first error or cancellation.

Drafts autosave to `$XDG_STATE_HOME/dolphin/editor.json`
(`~/.local/state/dolphin/editor.json` by default), including unsaved SQL and
closed tabs. The state file is restricted to its owner and contains SQL text as typed.
Connection credentials remain in the configured password store.

## Results grid

Each query can show several **Result** tabs and a **Messages** tab with affected
rows, warnings, timing, and errors. Drag column separators to resize, drag a
column header to reorder, and click a header to sort the loaded rows. Click a row
number, then Shift-click another to select a range. Right-click a cell or row
number to copy. Clipboard copies are capped at 16 MiB. Click a shortened value,
JSON cell, or blob to open its viewer.

Dolphin initially retains up to the **Row limit** across the script. **Load more**
extends that budget by one page on the original cursor, up to 1,000,000 retained
rows. **Finish at limit** discards excess rows, then continues the script within
the current budget. The connection stays busy while a result is paused. Loading
more rows clears the sort for the growing result set.

Fresh Docker fixtures seed `big_table` with 500,000 rows. To add it to an existing
development fixture, import [docker/big-table.sql](docker/big-table.sql) into its
`dolphin` schema.

### Release startup and idle memory

In a clean Debian 12 X11 smoke environment, the Debian package opened its
first visible window in 507 ms and used 119.4 MiB of connected idle RSS. The
AppImage, launched in extraction mode, measured 509 ms and 119.1 MiB.
[Smoke test details](docs/SMOKE_TEST.md)

### Scroll benchmark

Release build on an Intel Core i7-1165G7, using MySQL 8.4 over loopback and an
isolated X11 display with software rendering. The window was 960 × 640. RSS is
the Dolphin process's resident memory from `/proc/<pid>/status`, sampled while
wheel scrolling and scrollbar dragging after loading. The connected idle
baseline was **111.0 MiB**.

| Loaded rows | RSS while scrolling | Frames sampled | Mean frame interval | Max frame interval | Max UI work per frame |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 100,000 | 127.3 MiB | 402 | 4.73 ms | 10.64 ms | 1.02 ms |
| 500,000 | 190.0 MiB | 392 | 4.84 ms | 8.42 ms | 0.99 ms |

Run `RUST_LOG=dolphin::grid_frames=debug cargo run --release --locked` to repeat the
measurement. Set **Row limit** to 100000 and run
`SELECT * FROM big_table LIMIT 100000`. Then set it to 500000 and run
`SELECT * FROM big_table`. Scroll the grid in each case and pause to emit the
timing sample. The scrollbar reached rows 81,971 and 409,471 with the header
staying visible. Frame intervals include display scheduling and rendering.

## History, snippets, and export

Open **Query history** in the sidebar to search by SQL, connection, schema, or
outcome. **Open in editor** restores the SQL and its connection and schema in
a new tab. The **History limit** setting keeps the newest 200 entries by default,
with a maximum of 1,000 entries or 16 MiB. An entry with SQL too large for this
budget retains its execution details. The row count includes loaded result rows
and rows affected by writes.

Open **Saved snippets** to create, edit, or open reusable SQL. A new snippet starts
with the active editor text. Assign it a name and optional folder. History and
snippets are stored in owner-only files under `$XDG_STATE_HOME/dolphin`
(`~/.local/state/dolphin` by default), including the SQL text.

Choose **Export** on a result tab, select a format, and pick a destination in
the native save dialog. Export uses the currently loaded rows in their displayed
sort and column order. For the 500,000-row fixture, set **Row limit** to 500000
before running `SELECT * FROM big_table`. The file is published after the
export completes. On Linux the save dialog uses the XDG Desktop Portal or its
Zenity fallback. [Native dialog dependencies](https://docs.rs/rfd/0.18.0/rfd/#linux--bsd-backends)

- CSV and TSV include a header. `\N` represents NULL, and a leading backslash in a non-NULL value is doubled.
- JSON uses a column-name array and a row array, so duplicate column aliases are preserved. Decimal values are strings to retain their precision. Binary values are hexadecimal strings.
- SQL export generates INSERT statements in the connection’s dialect for the table name entered in the menu. Create the target table first, use unique column aliases, and import with a UTF-8 client connection.

The release build exported all 500,000 fixture rows to a 13,919,821-byte CSV on
X11. Process RSS rose from 189.9 MiB with the result loaded to a sampled peak
of 191.2 MiB during export. With disk sync deliberately delayed, the history
window opened while the export was still in progress.

## Table inspector

Double-click a table or view in the schema browser, or right-click it and
choose **Inspect**. Open **Columns**, **Indexes**, **Foreign keys**, **DDL**,
or **Triggers** to inspect its structure. Click a foreign key's referenced
table to open it in another tab. **Copy DDL** copies the server definition,
and **Refresh structure** reloads the metadata.

Open **Data** to browse the first 100 rows, or choose **Select Rows – Limit
1000** from the sidebar context menu to open a 1,000-row page. Change **Page
size** or enter a SQL predicate without the WHERE keyword (for example
`id > 10`), then choose **Apply filter**. The field accepts one expression and
excludes SQL comments, statement separators, and parameter placeholders.
Click a column header to sort across all matching rows on the server. Use
**Previous** and **Next** to page through that order. Dolphin uses a primary
key or a suitable unique index to break sorting ties when available. Tables
without either can have unstable page order, and concurrent writes can move
rows between pages.

Fresh MySQL and MariaDB fixtures include composite keys, a generated column,
a partitioned table, and identifiers with embedded backticks. To add them to
an existing development fixture, import [docker/inspector.sql](docker/inspector.sql)
into its `dolphin` schema.

![Table inspector with the server definition and linked metadata](docs/images/inspector.png)

### Editing data

Double-click a cell or choose **Edit cell** from its context menu. Choose
**Value** or **NULL**, then **Stage change**. Use **Insert row** to stage a new
row and leave fields at **Default** to use server defaults. Right-click a row
number and choose **Stage delete** to mark it for removal. Dolphin highlights
staged changes and keeps them on the current page. Use **Discard all** to clear
them.

Choose **Review & apply** to see prepared SQL and its parameters, then
**Confirm apply** to commit the batch. One server error or a change to an
original row rolls back the batch. Reload after a conflict before restaging.
Apply uses its own transaction. MySQL, MariaDB, and PostgreSQL use a separate connection for staged edits. For SQLite, close any SQL editor transaction before applying staged edits. Cancel is available until the commit begins.

Editing requires a table with a primary key or unique index on columns. MySQL and MariaDB also require InnoDB.
Updating or deleting a row requires a unique key with non-NULL values on that
row. Generated columns and fields requiring spatial or vector expressions
remain read-only. Server triggers and cascading foreign keys run normally.
Trigger writes to nontransactional tables can survive a rollback. Dolphin
accepts up to 100 staged rows per batch.

### SQL completion and safe updates

Suggestions appear as you type. Use **Ctrl+Space** to reopen them, **↑/↓** to
choose, and **Tab** or **Enter** to insert. **Escape** closes the list. Dolphin
suggests keywords, functions, schemas, tables, columns from named sources, and
saved snippets. Type `sel` for `SELECT * FROM`. A qualifier such as `e.` in
a query with `FROM employees AS e` suggests columns from `employees`.
Hover a column reference to see its cached SQL type.

Dolphin loads metadata on demand. **Refresh** in the schema browser and DDL
run in the editor invalidate the connection’s metadata. Completion uses the
active statement and resolves named tables, views, and aliases. Completion is
available in drafts up to 128 KiB.

Open **SQL tools** and choose **Format SQL** to format the current draft.
Dolphin keeps drafts with custom `DELIMITER` directives or changes to
significant tokens as entered.

**Confirm UPDATE/DELETE without WHERE** is on by default and persists across
restarts. When a selection or script contains an unfiltered UPDATE or DELETE,
Dolphin asks before running any statement in that batch. The setting is in
**SQL tools**.


## Settings and connection colors

**Settings** contains the theme, editor font and size, default row cap,
history retention, safe-updates confirmation, and a keyboard reference.
The **System** theme follows the desktop theme reported to Dolphin.
In a connection profile, choose a **Color tag** or use **Production red**.
Editor and inspector tabs show the profile color.

![Dolphin Settings](docs/images/settings.png)

## Known issues

- Completion covers named sources in drafts up to 128 KiB. Formatting
  preserves custom `DELIMITER` scripts as entered.
- Offset pagination can shift when another client writes to the table.
  Keyless tables can also have unstable page order.
- PostgreSQL `COPY` uses a separate protocol and is available through `psql`. SQLite resolves unqualified names in native lookup order. Qualify names when working with attached databases.
- Trigger effects on MySQL or MariaDB nontransactional tables follow the server's own commit and rollback behavior.
- Linux graphics drivers and desktop integration services come from the host.
  Use an encrypted-file password store if your desktop has no Secret Service.
