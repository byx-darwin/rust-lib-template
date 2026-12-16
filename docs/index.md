# Documentation Index

## Getting Started

- [Architecture](./architecture.md) — workspace layout and dependency flow.
{% if project_kind != "server" -%}
- [CLI Patterns](./cli-patterns.md) — argument parsing, error handling, output, and conventions for CLI tools.
- [Config](./config.md) — CLI configuration, environment variables, and platform directories.
- [Shell Completions](./shell-completions.md) — generation and installation of tab completions.
{%- endif %}

## Development

- [TDD Guide](./tdd.md) — test-driven development patterns.
- [Verification Guide](./agents/verification.md) — checks by change and generated profile.
- [Pre-commit Usage](./pre-commit-usage.md) — how to install and run repository pre-commit hooks.
- [Release](./release.md) — release checklist, changelog, and distribution packaging.

## Reference

- [AGENTS.md](../AGENTS.md) — project rules, skill entry points, and delivery requirements.
- [Issue Tracker](./agents/issue-tracker.md) — GitHub Issues and workflow conventions.
- [Triage Labels](./agents/triage-labels.md) — label names and meanings for issue triage.
- [Domain Documentation](./agents/domain.md) — glossary and architecture decision records.
- [CONTRIBUTING.md](../CONTRIBUTING.md) — how to contribute.
- [SECURITY.md](../SECURITY.md) — security policy and vulnerability reporting.
