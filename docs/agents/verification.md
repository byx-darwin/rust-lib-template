# Verification Guide

Use the [TDD guide](../tdd.md) for test patterns and follow the validation schedule
here. Run targeted tests for RED and GREEN. Before delivery, verify the normal
entry points and run the applicable gates in the table. Reuse evidence when the
candidate content, binary, toolchain, dependencies, platform, options, and
coverage match.
When a prerequisite fails, report the blocked check and run independent checks.

| Change | Verification |
| --- | --- |
| Documentation, specs, or agent instructions | Check the diff, rendered text, relative paths, headings, and indexes. Run `make check-agent-sync` when the shared agent entry changes. Check generated profiles when the change affects what a project receives. |
| Rust behavior, tests, example code, build scripts, feature flags, or manifests | Run the affected tests, then `make build`, `make test`, and `make lint` in the generated workspace. `make test` uses nextest and a separate Cargo doctest run. Lint uses nightly rustfmt and workspace Clippy. For CI parity use locked workspace, feature, and target settings from the workflow. |
| Dependencies, locks, licensing, supply chain, or release packaging | Run both `cargo deny check` and `cargo audit`. Check the declared MSRV against the resolved lockfile when dependency or toolchain compatibility is affected. Record missing tools, skipped checks, and failures separately. |

{% if project_kind != "server" -%}
## CLI contracts

Use the actual binary produced by the candidate build and an isolated platform config
directory. Check argument and configuration precedence, stdout results, stderr
diagnostics, and the process exit code. Check help and completions with invalid
application config when those entry points are affected. Exercise Unix signals on
Unix. Use [CLI integration tests](../../.agents/skills/testing-rust-cli/SKILL.md)
and the available process-level logging tests.

{% endif -%}
{% if project_kind != "cli" -%}
## Server contracts

Use [Laravel behavior tests](../../.agents/skills/testing-laravel-rust-apps/SKILL.md)
for application behavior. Pass the candidate binary from the same build to
`apps/server/tests/smoke.py` for Volo startup, selected routes, streaming, sessions,
and Unix SIGTERM behavior. Keep the listening address, credentials, databases,
queues, cache, and telemetry targets isolated. Use only the configured modules.

For changed HTTP behavior, check success, rejection, and boundaries. Verify status
and headers, including the service-generated request ID on API routes. Exercise
both JSON and Protobuf when they expose the affected operation. Check the
configured Protobuf body limit when the change affects Protobuf body handling.
For rate limits, verify admission and rejection against the app-provided counter
and exercise shared quota when both protocols expose the same operation. The
starter session route and test-only counter do not exercise application sign-in,
authorization policy, or persistent rate limiting.
Run Traceway loopback checks when export or sanitization changes.

{% endif -%}
## Template maintenance

When the checkout contains `cargo-generate.toml`, use a disposable directory outside
the source checkout. For a clean baseline export the tracked tree. For a candidate
with local changes, export its intended tracked and new source files. Preserve
Liquid expressions in that source copy. Run generation for each affected
`project_kind` with `--no-workspace --vcs none --silent` and explicit profile options.
The generated application workspace does not require the generator.

From each generated root, run `make check-agent-sync`. From the template source,
use the existing Python 3.11 environment for
`scripts/test-generated-skills.py` and
`scripts/check-generated-skills.py <profile> <generated-root>`.
Their dependencies are listed in `scripts/generated-skills-requirements.txt`.
Run the regression script when changing the checker or generation exclusions.
The checker validates the rendered guides and indexes, profile-specific skills,
third-party notices, and files that should stay with the template. Use the
template workflow to identify the profiles and locked checks needed for Rust and
dependency changes. When adding an option, test an off case and the applicable
enabled combinations.

## Evidence and cleanup

Record which profile, options, input revision and changes, toolchain, and commands
produced each result. Distinguish local mock tests, process smoke, and remote CI
from deployments and live-service checks. Protect user files and existing
processes. At the end of a run, verify cleanup of its disposable files, listeners,
containers, or databases, and retain the needed redacted evidence.
