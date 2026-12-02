# Dolphin

Dolphin is a native Linux GUI client for MySQL and MariaDB, built in Rust with eframe and egui. Its welcome screen lets you manage and test saved connections.

## Run and test

Install the current stable Rust toolchain with `rustfmt` and `clippy`. Running the app requires a Wayland or X11 desktop with OpenGL support. On Debian/Ubuntu, install the build prerequisites with `sudo apt install build-essential pkg-config libgl1-mesa-dev libwayland-dev libxkbcommon-dev`.

```sh
cargo run --locked
cargo test --locked
make check
```

`make check` runs the same format, Clippy, test, and build commands as GitHub Actions. Set `RUST_LOG` to change the log filter, for example `RUST_LOG=dolphin=debug cargo run --locked`.

## Saved connections

Use **New connection** to enter a name, server, port, user, and optional default schema. **Test connection** checks the current form and displays the latency or error. Use **Edit**, **Duplicate**, or **Delete** next to a saved connection to manage it.

Profiles live in `~/.config/dolphin/connections.toml` (or `$XDG_CONFIG_HOME/dolphin/connections.toml`). Passwords go to the desktop's Secret Service by default. When entering a password, you can explicitly select **Encrypted file** and choose a passphrase. Dolphin saves an age-encrypted file under `dolphin/passwords/` in your config directory. Enter its passphrase when testing a saved connection that uses this option. Leave the password field empty to retain an existing password, or select **Forget saved password** and save to clear it.

The default SSL mode, `PREFERRED`, uses TLS when the server supports it. `REQUIRED` requires TLS, and `VERIFY_IDENTITY` also checks the server's certificate and hostname against the system trust store.

## Sessions

Double-click a saved connection name or choose **Connect**. Each connected
profile has its own session in the sidebar. Use **Cancel query** to interrupt
execution. Dolphin closes the connection if it cannot confirm server-side
cancellation. Idle sessions are pinged every five seconds. **Reconnect** starts
a fresh session without rerunning SQL.

The row limit starts at 10,000 and is editable above the results.
`RUST_LOG=dolphin::frames=debug cargo run --locked` logs frame timing while queries run.

## Test databases

With Docker and the Compose plugin, run `docker compose up --wait` (or `make db-up`). Both databases listen on loopback and use the local fixture credentials `dolphin` / `dolphin` and schema `dolphin`.

| Service | Host | Port |
| --- | --- | --- |
| MySQL 8.4 | `127.0.0.1` | `3307` |
| MariaDB 11.4 | `127.0.0.1` | `3308` |

Both servers have seeded `departments`, `employees`, and `column_types` tables. The type fixture has a populated row and a row of NULL values, with additional `INET4`, `INET6`, and `UUID` columns on MariaDB.

```sh
docker compose exec -T mysql mysql --default-character-set=utf8mb4 -udolphin -pdolphin dolphin -e 'SELECT * FROM employees;'
docker compose exec -T mariadb mariadb --default-character-set=utf8mb4 -udolphin -pdolphin dolphin -e 'SELECT * FROM employees;'
cargo test --locked --test mysql_connection -- --ignored
```

`docker compose down` stops the servers and preserves their data. Seed scripts run on first initialization. Use `docker compose down -v` to delete both development volumes when you want a fresh seed.

## Source layout

| Module | Responsibility |
| --- | --- |
| `ui` | egui views |
| `app` | Application state and command/event types |
| `db` | Database backend trait |
| `storage` | Persistence boundary |

## Browse a schema

Open a saved connection, expand **Schemas** in the sidebar, then expand a schema
and an object group. The filter matches schema and object names as you type
without querying the server. Expand a table or view to fetch its columns.
Table row counts are estimates supplied by the server. **Refresh** reloads the
catalog and clears the column cache for that session.

Set `RUST_LOG=dolphin::catalog=debug` to see catalog and column fetches. The
Compose seed includes a view, routine, trigger, and disabled event for testing
the browser. Existing fixture volumes retain their original seed.

## SQL editor

Open a connection or choose **SQL editor** in the sidebar. Use **+ Tab** to open
another draft, choose **Rename tab** to name it, and use **Reopen tab** to
recover a closed draft. Each draft remembers its connection and default schema.
A blank schema uses the connection's current schema. Tabs on the same connection
share its server session.

- **Ctrl+Enter** runs the statement at the caret.
- **Ctrl+Shift+Enter** or **F5** runs the selection, or the whole script with no selection.
- **Ctrl+F** finds literal text, **Ctrl+H** opens replace, and **Ctrl+/** toggles line comments.

The editor understands MySQL-style quoting, comments, and `DELIMITER` directives.
It uses the default MySQL backslash escape rules. A script stops on the first
error or cancellation.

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
