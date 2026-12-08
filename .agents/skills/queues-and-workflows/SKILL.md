---
name: queues-and-workflows
description: Use when adding Laravel jobs, queue workers, events, scheduled tasks, or durable workflows to a generated server.
---

# Queues, workflows, and scheduling

Read `queues.md`, `workflows.md`, `events.md`, and `scheduling.md` from the [resolved Laravel documentation](../writing-laravel-rust-apps/SKILL.md#locate-documentation-for-the-resolved-version).

- Use jobs for work that needs retries, workflows for durable multistep processes or waits, events to decouple side effects, and in-process tasks for work that may be lost on restart.
- Check the configured `QUEUE_CONNECTION`. The synchronous driver executes jobs inline. For Redis, run `cargo run --locked -p example-server -- queue:work` in a separate process, substituting the server package name.
- When a Redis instance serves both cache and sessions or queues, use a `REDIS_URL` without a database suffix and separate `REDIS_DB` from `REDIS_CACHE_DB`. With a database enabled, run the queue migration before the worker. The Redis queue profile without a database reports and discards terminal failures.
- Give queued jobs owned data or stable IDs. Ensure the Rust modules for jobs, listeners, and workflows are compiled, and follow the installed guide for discovery or registration.
- Keep durable workflow side effects inside named replay-safe steps. Keep schedule callbacks thin so the underlying job or action can be tested directly.

Test dispatch and job behavior separately. The existing smoke test covers in-flight HTTP requests. Test worker lifecycle separately when changing it. See the [testing skill](../testing-laravel-rust-apps/SKILL.md) for subsystem fakes.
