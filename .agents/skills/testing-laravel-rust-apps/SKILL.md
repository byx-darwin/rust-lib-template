---
name: testing-laravel-rust-apps
description: Use when testing Laravel routes, validation, permissions, database effects, queued jobs, or the real Laravel + Volo HTTP connection.
---

# Testing Laravel for Rust applications

Read `testing.md` and the relevant subsystem guide from the [resolved Laravel documentation](../writing-laravel-rust-apps/SKILL.md#locate-documentation-for-the-resolved-version).

## Application behavior

- Where a test factory is available, use Laravel's in-process HTTP helpers. Cover applicable authentication and authorization failures, field errors, success responses, and observable database or dispatch effects.
- Use isolated database fixtures. Keep a named fake guard alive while making the request and asserting queued work, mail, events, or HTTP side effects.
- Test jobs, listeners, and scheduled actions directly. Use framework clock controls for time-sensitive behavior where the installed test API supports them.
- In the binary starter, put in-process tests near `app::configure` in `apps/server/src/app.rs`. The starter test passes an isolated `Env`, builds the application with `try_create` and sends requests through `laravel::testing::MakesHttpRequests`. For database tests, use an explicit test-only `DATABASE_URL` for the selected driver before running migrations.
- Laravel 0.2.0 also accepts `#[laravel::test(app = test_app)]` with a test factory defined in that module. A SQLite test factory can use `sqlite::memory:` and `refresh_database()`. Check for an application library and `app::testing::create` when using the default factory lookup in upstream examples.

## Real HTTP connection

From the generated workspace root, initialize the lockfile if needed, build the workspace, and run its smoke test. Replace `example-server` with the actual server binary name.

```sh
test -f Cargo.lock || cargo generate-lockfile
cargo build --locked --workspace
python3 apps/server/tests/smoke.py target/debug/example-server
```

The smoke test covers selected routes, session cookies across connections, Volo launch modes, streaming, and in-flight HTTP requests during SIGTERM where available. For a Redis profile, use a local test instance in `REDIS_URL`. Run `cargo test --locked --workspace --all-features` for the Rust suite.
