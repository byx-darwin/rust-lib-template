# Architecture

This document describes the workspace layout of `{{ project-name }}` and the rationale behind it.

## Workspace Layout

```
{{ project-name }}/
├── apps/
{%- if project_kind == "both" %}
│   ├── cli/          # CLI binary
{%- elsif project_kind == "cli" %}
│   └── cli/          # CLI binary
{%- endif %}
{%- if project_kind != "cli" %}
│   └── server/       # Laravel + Volo-HTTP server binary
{%- endif %}
├── crates/
│   └── core/         # Library crate — public API, domain types
{%- if project_kind != "cli" %}
├── database/migrations/  # Registered when a database driver is selected
{%- endif %}
├── docs/             # Project documentation
├── specs/            # Feature specifications
├── Cargo.toml        # Workspace manifest
├── Makefile          # Automation targets
├── AGENTS.md         # Project agent guide
└── CLAUDE.md         # Imports AGENTS.md for Claude Code
```

## Crate Roles

### `crates/` — Libraries

Library crates hold the public API, domain types, business logic, and core abstractions. They are:

- **Reusable**: other tools and libraries can depend on them.
- **Testable**: unit tests and doc tests cover the logic without needing a binary.
- **Versioned**: each library crate has its own semver, changelog entry, and API stability guarantees.

The main library crate is `crates/core`. It exposes:

- Domain types (with `Debug`, `Serialize`/`Deserialize`, conversion traits).
- `thiserror`-based error enums.
- Pure functions and async workflows for core operations.

### `apps/` — Binaries

The binary entry points load configuration, wire application modules and return an exit status. Put application-specific code in the owning binary's modules. Put domain behavior shared by callers in `crates/core`.

{%- if project_kind == "cli" or project_kind == "both" %}

The CLI in `apps/cli` uses clap and keeps command implementations in `src/commands/`. See [CLI configuration](config.md) for file, environment and command-line settings.
{%- endif %}
{%- if project_kind != "cli" %}

## Server layout

```text
apps/server/
├── build.rs                  # Cargo watches migrations when a driver is enabled
├── database/queue-migrations/ # Embedded with a database driver and Redis queue
├── resources/views/          # Embedded when MiniJinja is selected
├── src/
│   ├── main.rs                # Run Laravel and shut down process resources
│   ├── app.rs                 # Assemble the application and attach logging hooks
│   ├── serve.rs               # Laravel serve command, Volo listener and shutdown
│   ├── volo_adapter.rs        # Peer address and streaming HTTP body conversion
│   ├── deployment.rs          # Environment and version configuration
│   ├── logging/               # Shared log field projection
│   ├── bounded_file.rs        # Optional size-rotated JSONL writer
│   ├── order_logging.rs       # Structured order event and disclosure policy
{%- if server_http_client %}
│   ├── integrations/         # Optional Volo-HTTP outbound client
{%- endif %}
{%- if traceway %}
│   ├── traceway.rs            # Optional OTLP logs, traces and metrics
{%- endif %}
│   ├── routes/
│   │   ├── mod.rs             # Register each route file with its middleware group
│   │   ├── api.rs             # /api/version
{%- if laravel_session != "off" %}
│   │   ├── web.rs             # /session
{%- endif %}
│   │   └── system.rs          # /health, /stream, and /preview when selected
│   └── http/
│       ├── mod.rs
│       ├── errors.rs          # API status mappings, request IDs, and error encoding
│       └── handlers/
│           ├── mod.rs
│           ├── system.rs
{%- if laravel_session != "off" %}
│           ├── session.rs
{%- endif %}
│           └── version.rs
└── tests/                    # Process smoke and logging checks
```

### Startup and configuration

Run server and Laravel console commands from the workspace root. The first build resolves the selected modules. If needed, run `cargo generate-lockfile` first and keep that file for later `--locked` commands.
{%- if laravel_session != "off" %}

Web sessions require an `APP_KEY`. For a fresh local project, generate the key in the workspace's `.env` before starting the server. Set a persistent `APP_KEY` in the deployment environment.

```sh
cargo run --locked -p {{ project-name }}-server -- key:generate
```
{%- endif %}

```sh
make run-server
cargo run --locked -p {{ project-name }}-server -- route:list
```

`main.rs` runs the builder returned by `app::for_process()`. Laravel dispatches `serve` when no command is given. The `serve` command binds the configured address and forwards requests to the Laravel router through `volo_adapter.rs`. It keeps the optional file writer alive until the listener finishes draining.

`app::configure(env)` is the shared entry point for application defaults, deployment configuration, route groups, commands and selected Laravel modules. `app::for_process()` reads the process environment and workspace `.env`, then attaches the runtime logging hooks. Process variables take precedence over `.env`. Use `SERVER_ADDR` to set the listener and `APP_URL` to set the public URL and accepted host. The `serve --host` and `--port` flags override the bind address. See [server configuration examples](../README.md#laravel--volo-http-服务器).

The Rust test next to `app::configure` supplies an explicit `Env` and exercises the assembled application through Laravel's in-process request helpers. The process smoke tests open real sockets and exercise the Volo transport.

### Routes and application modules

Register method, path and middleware group in `routes/`. Implement HTTP input extraction and responses in `http/handlers/`, grouping larger handlers by resource. Laravel supplies the `/api` prefix for `routing.api` and the web middleware for `routing.web`. The `system` routes are registered without either group. The public paths and middleware groups follow the examples in the table.

| Path | Group | Behavior |
| --- | --- | --- |
| `/api/version` | API | Returns the configured deployment version |
| `/health` | System | Returns `ok` |
| `/stream` | System | Sends two chunks, including during graceful shutdown |
{%- if laravel_views %}
| `/preview` | System | Renders the embedded MiniJinja view |
{%- endif %}
{%- if laravel_session != "off" %}
| `/session` | Web | Counts visits using a session cookie |
{%- endif %}

Add `http/middleware/` for request middleware and register it through Laravel. Add `config/`, `models/`, `jobs/` or `console/` as the corresponding code is introduced. For business modules shared by HTTP and jobs, keep the operation in a service or a feature module and call it from the handler. Declare new modules in their parent module file. This template uses the Laravel 0.2.0 layout inside the server binary crate. [Laravel Rust directory structure](https://github.com/laravel/rust-framework/blob/v0.2.0/docs/structure.md)

When you add a route that should be identifiable in exported telemetry, add its static route template to the reviewed list in `apps/server/src/logging/mod.rs`.

### API errors and request IDs

The server attaches the shared error renderer to its Laravel router. Paths under `/api` return JSON Problem Details. When enabled, paths under `/pb` return `google.rpc.Status` with typed details. Both formats use the same HTTP status and public business code. The renderer also covers unknown API paths and unsupported methods.

Each API request receives a Laravel-generated `X-Request-Id`. Find the same ID in error details and request logs. Clients can read the header from success and error responses. Publish validation field paths at the route that declares its input schema. See the [HTTP error contract](../specs/server-http-errors-spec.md) for status mappings and migration guidance.

{%- if server_http_client %}

### Outbound HTTP client

Set `HTTP_CLIENT_UPSTREAMS` in the process environment or workspace `.env` to register public HTTPS providers. An empty configuration leaves the registry empty. Keep credentials in separate environment variables or a secret manager.

```json
{
  "directory": {
    "url": "https://directory.example.org",
    "settings": {
      "response_bytes": 16384,
      "max_in_flight": 4
    }
  }
}
```

Resolve `integrations::http_client::Client` through Laravel. Use `Operation::new("directory", "user_info", Method::GET, &["users", "me"])` to identify the provider, operation and relative path. Use `send_json` with typed `serde` data and `send_protobuf` with application-owned `prost` messages. A bodyless JSON call can pass `None::<&()>`. `CallOptions` accepts application-supplied authorization, query data and trusted request context. `send_empty`, `send_json_empty` and `send_protobuf_empty` require an empty successful response.

Calls send once by default. Select `Retry::ReadOnly` for a confirmed side-effect-free GET/HEAD, or `Retry::Idempotent` with a stable upstream-supported idempotency key. Both allow at most three attempts including the first, within one deadline. The client keeps status and validated Retry-After from unsuccessful responses. The application maps outbound errors to its API contract.

The default limits are 3 seconds through response headers (including DNS, TCP and TLS), 3 seconds per retryable attempt, 10 seconds total, 256 KiB per encoded request and response, and four concurrent calls per upstream within the process limit of sixteen. Use `headers_timeout_ms`, `attempt_timeout_ms` and `total_timeout_ms` to tune the budgets. A retryable attempt cannot exceed 3 seconds. Use an explicit empty-response method if the provider returns no bytes. Request-ID and trace-parent propagation are separate explicit upstream settings. Each attempt owns its DNS workers, including TCP fallback. The outbound client currently uses one HTTP/1.1 request per connection because Volo-HTTP 0.6.0 can detach a TLS handshake when reusing an idle connection. Duplicate upstream aliases are rejected at startup. See the [outbound HTTP spec](../specs/server-http-client-spec.md).

On Unix, the outbound TLS tests require the `openssl` command on `PATH` to generate a temporary test CA and certificate.
{%- endif %}

{%- if server_protobuf %}

### Protobuf over HTTP

`POST /pb/payload-length` accepts one `application/x-protobuf` message defined in `apps/server/proto/payload_length.proto`. Its JSON counterpart at `POST /api/payload-length` accepts `{"data":[97,98,99]}`. Both call the same payload-length operation. Define your own message types, routes, authentication, and error details when adding a real endpoint.

Laravel's `LimitBody` defaults to 2 MiB per request. Set `PB_MAX_REQUEST_BYTES` to a positive byte count to override the sample route. Register additional PB routes under `/pb/` and set `LimitBody` on routes that need a different limit. For another URL namespace, update the encoding selection in `http/errors.rs` when registering the routes. The API renderer encodes body-limit failures and routing failures as PB `google.rpc.Status` within the configured namespace. The handler checks the media type before reading the body and returns PB errors for unsupported media (`415`) and invalid protobuf (`400`). The reusable codecs and status encoder live in `crates/server-support`.
{%- endif %}
{%- if server_rate_limit %}

### Two-layer rate limiting

Implement the `CounterStore` interface in `crates/server-support` using your application storage. Its single operation must read, evaluate, and update the endpoint and optional personal bucket atomically. Pass a stable, namespaced endpoint key and an optional personal key derived after authenticating the caller. Use the same endpoint key for JSON and PB aliases. The application controls rule lookup and the shared clock that defines fixed windows.

In the server, call `RateLimiter::require` when configuring protected routes and provide the adapter. Call `check` with both buckets before executing the business operation. Return a rejected decision as `429` with the appropriate `Retry-After`, or `503` if the adapter is unavailable. The adapter used in the generated tests is compiled only for testing.
{%- if server_protobuf %}
Use `Rejected::into_protobuf_response` on PB routes to encode the same HTTP status and retry delay.
{%- endif %}
{%- endif %}

### Databases, migrations and queues

{%- if laravel_database != "none" %}

`app.rs` embeds `database/migrations/` from the workspace root. `apps/server/build.rs` watches the migration directory for changes. Set the selected driver's `DATABASE_URL` as needed and rebuild after adding a migration.

```sh
cargo run --locked -p {{ project-name }}-server -- make:migration create_devices_table
cargo run --locked -p {{ project-name }}-server -- migrate
```

Laravel asks for confirmation before running migrations when `APP_ENV` is unset or `production`. Set `APP_ENV=local` for local development.
{%- else %}

Generate with a database driver to enable application migrations. Database-backed projects keep them in the workspace's `database/migrations/` and register them in `app.rs`.
{%- endif %}
{%- if laravel_queue == "redis" %}

Set `REDIS_URL` for the Redis queue and run `cargo run --locked -p {{ project-name }}-server -- queue:work` from the workspace root.
{%- if laravel_database != "none" %}
The Redis queue's failed-job table migration is bundled separately in `apps/server/database/queue-migrations/` and runs with `migrate`.
{%- else %}
Failed jobs are logged and discarded when the template has no database driver.
{%- endif %}
{%- endif %}
{%- endif %}

## Dependency Flow

```
{%- if project_kind == "cli" or project_kind == "both" %}
apps/cli     ──> crates/core
{%- endif %}
{%- if project_kind != "cli" %}
apps/server  ──> crates/core
{%- endif %}
```

The dependency arrow is one-way: binaries depend on libraries, never the reverse. `crates/core` must not depend on any `apps/` crate. This enforces:

- **Compile-time isolation**: changing a binary does not recompile libraries.
- **API boundaries**: the library has no knowledge of CLI flags, config file paths, or logging backends.
- **Testability**: library tests are fast and deterministic; they do not need a CLI harness.

## When to Add a New Crate vs a New Module

| Situation                                      | Action                                    |
|------------------------------------------------|-------------------------------------------|
| New domain type or pure logic                  | Add a `pub mod` to `crates/core`.         |
| Functionality reused by multiple binaries      | New library crate under `crates/`.        |
| New binary (CLI, daemon, migration tool)       | New crate under `apps/`.                  |
| Private implementation detail                  | `mod` (non-`pub`) in the relevant crate.  |
| Integration specific to one binary            | Add a module in that binary. Extract a crate when another application needs the integration. |

### Crate splitting guidelines

Split to a new library crate when:

1. The module has significantly different dependencies (e.g., `crates/db` with `sqlx`).
2. The module has an independent release cadence.
3. Multiple binaries need it but `core` does not.
4. The compilation unit is large enough to benefit from parallel builds.

Keep modules together when:

1. They share the same dependency graph.
2. They evolve together and share types.
3. The API surface is small and the crate-count overhead is not justified.

## Workspace Cargo.toml

The root `Cargo.toml` is a workspace manifest:

```toml
[workspace]
members = ["crates/*", "apps/*"]
resolver = "3"

[workspace.package]
version = "0.1.0"
edition = "2024"
license = "MIT"
repository = "https://github.com/byx-darwin/rust-lib-template"

[workspace.lints.rust]
unsafe_code = "deny"
missing_docs = "warn"
missing_debug_implementations = "warn"
```

All crates inherit `[workspace.package]` and `[workspace.lints]` via:

```toml
[package]
name = "core"
version.workspace = true
edition.workspace = true
license.workspace = true

[lints]
workspace = true
```

## Compile Time Strategy

- Library crates compile in parallel.
- A binary change only re-links the final binary; library crates remain cached.
- CI pipelines can build and test libraries before building binaries.
- Feature flags in library crates allow consumers to pull in only what they need.
