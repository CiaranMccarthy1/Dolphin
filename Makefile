.PHONY: run check db-up db-down

run:
	cargo run --locked

check:
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings
	cargo test --locked
	cargo build --locked

db-up:
	docker compose up --wait

db-down:
	docker compose down

.PHONY: package
package:
	docker build --target artifacts --output type=local,dest=target/dist -f packaging/Dockerfile .
