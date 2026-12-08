---
name: database-and-models
description: Use when working on Laravel models, typed queries, relationships, factories, migrations, or the selected SQL driver in a generated server.
---

# Database, models, and migrations

Read `database.md`, `models.md`, `model-relationships.md`, `queries.md`, `migrations.md`, and `schema.md` from the [resolved Laravel documentation](../writing-laravel-rust-apps/SKILL.md#locate-documentation-for-the-resolved-version).

- Check the server manifest for `database-sqlite`, `database-postgres`, or `database-mysql` before using database APIs. Migration files or an empty migration directory can exist even when no driver is enabled.
- Use typed queries and relationships. Preload data used in list queries, bind externally supplied values, allowlist sort fields, and add a unique tie-breaker to paginated ordering.
- With a driver enabled, `apps/server/src/main.rs` registers the workspace's `database/migrations/` directory. Run `make:migration` and `migrate` through the server package from the workspace root. The server build watches the directory so new files are included on rebuild.
- Keep changes forward-only after a migration has run in a shared environment. Check transaction behavior for the selected driver. MySQL DDL can commit implicitly.
- Use framework migration helpers for framework-owned tables. The profile with Redis queues and a database registers the existing queue migration in `apps/server/database/queue-migrations/`.

Verify migrations and queries on an isolated test database using the selected driver. Test persisted behavior with real fixtures.
