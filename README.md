# Dolphin

Dolphin is a native Linux GUI client for MySQL and MariaDB, built in Rust with eframe and egui. The application currently opens a placeholder workspace with a connections sidebar and a status bar.

## Run and test

Install the current stable Rust toolchain with `rustfmt` and `clippy`. Running the app requires a Wayland or X11 desktop with OpenGL support. On Debian/Ubuntu, install the build prerequisites with `sudo apt install build-essential pkg-config libgl1-mesa-dev libwayland-dev libxkbcommon-dev`.

```sh
cargo run --locked
cargo test --locked
make check
```

`make check` runs the same format, Clippy, test, and build commands as GitHub Actions. Set `RUST_LOG` to change the log filter, for example `RUST_LOG=dolphin=debug cargo run --locked`.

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
```

`docker compose down` stops the servers and preserves their data. Seed scripts run on first initialization. Use `docker compose down -v` to delete both development volumes when you want a fresh seed.

## Source layout

| Module | Responsibility |
| --- | --- |
| `ui` | egui views |
| `app` | Application state and command/event types |
| `db` | Database backend trait |
| `storage` | Persistence boundary |
