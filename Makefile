.DEFAULT_GOAL := help

help: ## Show this help
	@grep -E '^[a-zA-Z_-]+:.*?## .*$$' $(MAKEFILE_LIST) | sort | \
		awk 'BEGIN {FS = ":.*?## "}; {printf "\033[36m%-22s\033[0m %s\n", $$1, $$2}'

build: ## Compile the project
	@cargo build --workspace

check: ## Fast compile check (no codegen)
	@cargo check --workspace --all-targets --all-features

{% if project_kind == "server" -%}
run: run-server ## Build and start the HTTP server
{% else -%}
run: ## Build and run the CLI with --help
	@cargo run -- --help
{% endif -%}
{% unless project_kind == "cli" -%}

run-server: ## Build and start the HTTP server
	@cargo run --package {{ project-name }}-server

.PHONY: run-server
{% endunless -%}

test: ## Run tests with nextest and run doctests
	@cargo nextest run --workspace --all-features
	@cargo test --workspace --all-features --doc

fmt: ## Check code formatting with nightly rustfmt
	@cargo +nightly fmt -- --check

clippy: ## Lint with pedantic clippy rules
	@cargo clippy --workspace --all-targets --all-features -- -D warnings

lint: fmt clippy ## Run fmt and clippy

audit: ## Run security audit (deps + supply chain)
	@cargo deny check
	@cargo audit
	@cargo vet check 2>/dev/null || echo "cargo-vet not configured; run 'cargo vet init' to set up"

ci: lint test audit ## Run lint, tests, and dependency audit

install-tools: ## Install development toolchain
	@pip install pre-commit 2>/dev/null || echo "Install pre-commit manually"
	@cargo install cargo-deny --locked 2>/dev/null || true
	@cargo install cargo-audit --locked 2>/dev/null || true
	@cargo install cargo-nextest --locked 2>/dev/null || true
	@cargo install cargo-vet --locked 2>/dev/null || true
	@cargo install typos-cli 2>/dev/null || true
	@cargo install cargo-release --locked 2>/dev/null || true
	@which gitleaks >/dev/null 2>&1 || echo "Install gitleaks: https://github.com/gitleaks/gitleaks#installing"
	@pre-commit install
	@echo "Run 'pre-commit run --all-files' to verify."

{% if project_kind == "server" -%}
install: build ## Install the server binary locally
	@cargo install --path apps/server
{% else -%}
install: build ## Install the CLI binary locally
	@cargo install --path apps/cli

completions: build ## Generate shell completions (bash, zsh, fish)
	@mkdir -p completions
	@cargo run -- completions bash > completions/{{ project-name }}.bash
	@cargo run -- completions zsh > completions/_{{ project-name }}.zsh
	@cargo run -- completions fish > completions/{{ project-name }}.fish
	@echo "Completions generated in ./completions/"

.PHONY: completions
{% endif -%}

watch: ## Watch for changes and check (requires cargo-watch)
	@cargo watch -x check

test-watch: ## Watch for changes and run tests (TDD mode)
	@cargo watch -x "nextest run --all-features"

bench: ## Run benchmarks
	@cargo bench --workspace

{% unless project_kind == "server" -%}
bench-cli: build ## Benchmark CLI binary with hyperfine
	@which hyperfine >/dev/null 2>&1 || { echo "Install hyperfine first"; exit 1; }
	@hyperfine --warmup 3 'cargo run -- --help'

.PHONY: bench-cli
{% endunless -%}

coverage: ## Generate test coverage report
	@cargo llvm-cov --html --open

docs: ## Generate and open API documentation
	@cargo doc --no-deps --open

release-dry-run: ## Preview release without executing
	@cargo release --dry-run

update-submodule: ## Update git submodules recursively
	@git submodule update --init --recursive --remote

check-agent-sync: ## Verify Claude Code imports the project agent guide
	@test -s AGENTS.md || { \
		echo "AGENTS.md must contain the project-level agent instructions."; \
		exit 1; \
	}
	@test -f CLAUDE.md && test "$$(tr -d '\r' < CLAUDE.md)" = '@AGENTS.md' || { \
		echo "CLAUDE.md must contain the @AGENTS.md import."; \
		exit 1; \
	}

release: ## Tag and publish a release
	@cargo release tag --execute
	@git cliff -o CHANGELOG.md
	@git commit -a -n -m "chore: update CHANGELOG.md" || true
	@git push origin master
	@cargo release push --execute

.PHONY: help build check run test test-watch fmt clippy lint audit ci install-tools install \
        watch bench coverage docs release-dry-run \
        update-submodule check-agent-sync release
