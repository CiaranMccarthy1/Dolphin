# Dolphin architecture

```mermaid
flowchart LR
    UI["egui views"] --> App["App state and reducers"]
    App -->|"commands over mpsc"| Worker["Tokio worker"]
    Worker -->|"events over mpsc"| App
    Worker --> Session["One task per connection"]
    Session --> Backend["DbBackend"]
    Backend --> MySQL["MySQL and MariaDB"]
    Backend --> PostgreSQL
    Backend --> SQLite
    Worker --> Storage["Profiles, drafts, history, and secrets"]
```

## Boundaries and threading

- `src/ui` renders views and collects intent. It uses app models and actions.
  The UI thread performs layout and bounded formatting of visible cells.
- `src/app` owns the editor workspace, schema cache, inspector tabs, result
  batches, and pending operations. Reducers apply events to that state. The
  worker owns filesystem operations and delegates blocking work to Tokio's
  blocking pool.
- `src/db` defines `DbBackend`, the catalog, and typed query events. `MySql`
  supplies MySQL and MariaDB support through `mysql_async`. PostgreSQL uses
  `tokio-postgres`. Both network drivers use rustls. SQLite uses bundled SQLite
  through `rusqlite` on Tokio's blocking pool with each session serialized.
  Backends own catalog queries, browsing, and editing.
- `src/storage` locates XDG state and config directories, atomically writes
  preferences and drafts, and retrieves credentials from Secret Service or
  the explicitly enabled age-encrypted store.

The application sends an unbounded mpsc command and receives events from a
bounded queue. `EventSender` calls `egui::Context::request_repaint()` when
it delivers an event. The UI drains a bounded number of events per frame,
then schedules another repaint if work remains. The application runtime is
Tokio's multi-thread runtime. Each open profile has a serial session task.
Different profiles can execute concurrently.

A network session can own an OpenSSH subprocess with a local TCP forward bound
to loopback. The database drivers route the main, edit, and cancellation
connections to that endpoint while retaining the configured database hostname for
TLS verification. Dolphin keeps the loopback socket bound for the session and forwards traffic through a private OpenSSH socket.
Connection tests use the same path and release the subprocess when they finish.

## Queries and edits

Editor scripts are split on the session worker. Safe-updates review holds the
prepared batch before the worker sends its first statement. The worker streams
column definitions, typed row batches, affected rows, and warnings. The
bounded event channel and retained row cap constrain buffering. A paused
query keeps its cursor for **Load more**. The grid formats visible cells as it
renders them.

MySQL and MariaDB interrupt SQL with `KILL QUERY` on a control connection. PostgreSQL sends a protocol cancellation request and SQLite interrupts its worker.
Dolphin can close the session if interruption cannot be confirmed. Long
metadata reads use session cancellation. Data edits use a transaction. Network backends use a separate connection for edits. They validate the table definition and compare original
values with parameterized predicates before committing. A lost commit
acknowledgment is reported as an unknown outcome.

## Adding another backend

1. Implement [`DbBackend`](../src/db/mod.rs) in a new `src/db` module.
   Return catalog objects and typed `Cell` values. Stream rows within the
   requested cap and implement cancellation using that database's protocol.
2. Add a backend discriminator to stored profiles with a default for existing
   MySQL profiles. Route connection setup and the session task through the
   selected implementation. The trait uses opaque futures and streams, so
   dispatch can stay generic over each concrete backend.
3. Move engine-specific editor rules behind that dispatch as needed. Keep
   SQL dialect decisions in app or database code and keep the views driven by
   existing commands and typed events.
4. Add integration fixtures for connection errors, result decoding, row caps,
   cancellation, metadata mapping, and transactional edits.
