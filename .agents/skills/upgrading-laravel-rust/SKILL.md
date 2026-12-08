---
name: upgrading-laravel-rust
description: Use when upgrading or reviewing an upgrade to laravel-rust, Volo, or volo-http in a generated server or the template.
---

# Upgrading Laravel Rust and Volo

1. Check `apps/server/Cargo.toml` for exact pins, selected features, and dependency overrides. If the generated server has no `Cargo.lock`, run `cargo generate-lockfile` with the current constraints to establish a baseline. Record the resolved versions of `laravel-rust`, `volo`, and `volo-http` from the lockfile or `cargo pkgid`.
2. Confirm the target versions, their Rust requirements, and their release notes. Update the manifest constraints and the relevant lockfile packages, preserving the selected features. When changing the template, regenerate workspaces to resolve their selected profiles.
3. Read the target Laravel release's `docs/upgrade.md` using the [documentation locator](../writing-laravel-rust-apps/SKILL.md#locate-documentation-for-the-resolved-version), and read the matching [Volo release notes](https://github.com/cloudwego/volo/releases). Apply applicable Laravel changes from older to newer versions. Check startup, route registration, HTTP bodies, middleware, and configuration defaults.
4. Verify Skill examples against the new APIs. For a template change, generate `cli`, `server`, and `both` and exercise the optional features touched by the upgrade.
5. Run formatting, Clippy, tests, and the real HTTP smoke test. Run the workspace check with the declared minimum Rust version. Use the same dependency-checker version as CI when investigating advisory or license syntax differences.

Report actual resolved versions, changes affecting runtime configuration, and verification results.
