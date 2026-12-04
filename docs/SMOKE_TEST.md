# Linux smoke test

Use the release build and fresh Docker test volumes. The Compose profiles
use the database, user, and password `dolphin`. Connect to MySQL at
`127.0.0.1:3307` and MariaDB at `127.0.0.1:3308`. Use a disposable XDG
config and state directory when exercising deletes or clearing history.

## Build and installation

- [ ] Run `make check`, then `make db-up` and
  `cargo test --locked -- --ignored`.
- [ ] Run `make package`, then verify `target/dist/SHA256SUMS`.
- [ ] Install the Debian package with `sudo apt install ./dolphin-sql_0.1.0_amd64.deb`
  in a clean Debian-family environment. Verify the app appears as **Dolphin SQL**
  in the desktop launcher and starts with `dolphin-sql`.
- [ ] Give the AppImage execute permission and launch it. On a system without
  FUSE, use `./Dolphin-SQL-0.1.0-x86_64.AppImage --appimage-extract-and-run`.
- [ ] Open the app on X11 and Wayland. On a 2× display verify readable text,
  clickable controls, and an unclipped editor and grid.

## Application

- [ ] Open a pre-upgrade MySQL profile and verify its saved credentials and schema.
- [ ] Add PostgreSQL on `127.0.0.1:5433` and SQLite using an existing temporary database file. Test, save, reopen, and browse both profiles. Run a script, cancel a long query, run another query, page through results, and apply an edit through the inspector.
- [ ] Connect to a network database through a trusted OpenSSH jump host with database TLS verification enabled. Verify **Test connection**, run and cancel a query, apply an edit, and disconnect. Repeat with an untrusted SSH host key and a database hostname that differs from its certificate.
- [ ] Save both MySQL and MariaDB fixture profiles. Test a bad password and a valid password.
  Restart Dolphin and connect with both stored passwords.
- [ ] Set a red color tag on one profile. Open editor and inspector tabs on
  both connections and check their colors, connection labels, schemas, and
  server versions.
- [ ] Browse and filter schemas, expand `employees`, and inspect the columns,
  indexes, foreign keys, DDL, triggers, and data. Follow a foreign-key link
  and copy the DDL.
- [ ] Open **ER diagram** from a schema in the browser. Pan, zoom, fit, and
  open a table in the inspector. Hover a composite edge and check the ordered
  column pairs. Refresh the diagram after changing a foreign key.
- [ ] Run a statement and a multi-statement script in separate SQL tabs.
  Check the result tabs, Messages, last query time, and row count. Run
  `SELECT SLEEP(30)`, cancel it, and verify another session still responds.
- [ ] Query the seeded employees with a two-row cap. Load more, sort the
  retained rows, copy a cell, and export through the save dialog. The
  [large-result benchmark](../README.md#scroll-benchmark) covers scrolling
  at 100,000 and 500,000 rows.
- [ ] In `edit_items`, stage a value change, review the SQL, cancel the review,
  and verify the database value. Reopen the preview, confirm it, and verify
  the new value. Exercise insert and delete on the fixture.
- [ ] Complete an alias-qualified column, inspect its tooltip, and format
  a draft. Cancel an unfiltered UPDATE, then enable and disable the warning
  through Settings on the disposable fixture.
- [ ] Review query history, save a snippet, and reopen it in a draft.
- [ ] Set the theme, editor font and size, default row cap, and history limit.
  Check **Keyboard shortcuts** and **About Dolphin**. Restart and verify the
  preferences and draft text persist.

## Release verification

The 0.1.0 x86-64 packages were tested in separate Debian 12 containers. The
.deb installed with apt and ran an employee query against MySQL 8.4. The
AppImage ran the same query against MariaDB 11.4 using the extraction runtime.
Both opened an X11 window and submitted Wayland buffers at 2× scale to
headless Weston.

| Package | First visible X11 window | Connected idle RSS |
| --- | ---: | ---: |
| Debian package | 507 ms | 119.4 MiB |
| AppImage, extracted at launch | 509 ms | 119.1 MiB |

Startup was measured from process launch to the first visible X11 window.
Resident memory came from `/proc/<pid>/status` after a two-row result completed.
Both measurements used a 960 × 640 window with software rendering.

Final X11 checks also covered saved credentials after restart, readable
authentication errors, separate connection tabs, live light and dark themes,
persisted preferences, the row cap and Load more, query cancellation, sorting
and row copying, CSV export, the table inspector and DDL clipboard, staged
edits, safe-updates confirmation, and reopening history and snippets in the
editor. Unit and Docker
integration suites passed on the same release source. The release workflow and
desktop entry passed local validation.
