---
name: rust-cli-configuration
description: Use when adding settings to apps/cli, diagnosing TOML or environment overrides, or validating the effective value of a command flag.
---

# CLI configuration

Trace a setting from its source to the code that consumes it. The starter's [loader](../../../apps/cli/src/config.rs) uses defaults, then the platform config directory's `<project>/config.toml`, then the `CLI_` variables handled explicitly in that file. The [run handler](../../../apps/cli/src/commands/run.rs) applies a nonempty `--name` after the loader returns.

| Input to `run` | Current behavior |
| --- | --- |
| `CLI_NAME=from-env` and `--name demo` | The result uses `demo`. |
| `CLI_NAME=from-env` and `--name ''` | The empty flag falls back to `from-env`. |
| Empty `CLI_NAME` and `--name demo` | Configuration validation fails before the flag is applied. |
| A name longer than 256 bytes | The loader rejects an oversized environment or file value. A nonempty flag currently bypasses that limit. |
| Invalid TOML and `--name demo` | Parsing the selected file fails before overrides. |

For a new setting, specify its default, each supported source, how an empty value is interpreted, and which caller consumes it. If the contract limits the effective value, validate it after merging sources and cover the boundary in bytes, including multibyte input. Test malformed files separately from invalid field values.

Logging has a separate consumer. The subscriber reads `RUST_LOG` before clap parses `--verbose`. The current loader validates `CLI_LOG_LEVEL` and treats the presence of `CLI_VERBOSE` (even `0`) as true. Neither loaded field configures the subscriber. Use an observable debug event to test any change to this precedence. See [CLI I/O and errors](../rust-cli-io-and-errors/SKILL.md).
