.PHONY: dev build test seed demo clean install-ui

DATA_DIR := $(CURDIR)/data
DB_PATH := $(DATA_DIR)/traces.db
ARTIFACTS_DIR := $(DATA_DIR)/artifacts

seed:
	@mkdir -p $(ARTIFACTS_DIR)
	TT_DATA_DIR=$(DATA_DIR) PYTHONPATH=$(CURDIR)/runner python3 -m replay_engine.cli seed

seed-force:
	@mkdir -p $(ARTIFACTS_DIR)
	TT_DATA_DIR=$(DATA_DIR) PYTHONPATH=$(CURDIR)/runner python3 -m replay_engine.cli seed --force

install-ui:
	cd ui && npm install

build:
	cd proxy && cargo build --release
	cd ui && npm run build

test:
	cd proxy && cargo test
	PYTHONPATH=$(CURDIR)/runner python3 -m unittest discover -s $(CURDIR)/runner/tests -v

demo:
	TT_PROXY_URL=http://127.0.0.1:8080 PYTHONPATH=$(CURDIR)/runner python3 -m replay_engine.cli demo-capture

## Single-command local startup: seeds fixture, starts Python replay runner (:8081),
## Rust streaming proxy (:8080), and React inspector UI (:5173).
dev: seed
	@echo "Starting Time-Travel Proxy stack..."
	@echo "  - Replay Runner + Mock Upstream : http://127.0.0.1:8081"
	@echo "  - Rust Streaming Proxy & API    : http://127.0.0.1:8080"
	@echo "  - React Trace Inspector UI      : http://127.0.0.1:5173"
	@bash -c '\
		set -e; \
		trap "kill 0" EXIT INT TERM; \
		TT_DATA_DIR=$(DATA_DIR) PYTHONPATH=$(CURDIR)/runner python3 -m replay_engine.cli serve --host 127.0.0.1 --port 8081 --seed-if-empty & \
		TT_DATA_DIR=$(DATA_DIR) TT_LISTEN_ADDR=127.0.0.1:8080 TT_RUNNER_URL=http://127.0.0.1:8081 TT_DEFAULT_UPSTREAM=http://127.0.0.1:8081/mock-upstream cargo run --manifest-path $(CURDIR)/proxy/Cargo.toml & \
		(cd $(CURDIR)/ui && npm run dev) & \
		wait \
	'

clean:
	rm -rf $(DATA_DIR) proxy/target ui/dist
