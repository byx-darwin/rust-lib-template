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

For logging, `run` resolves the first applicable source in this order: `RUST_LOG`, `--verbose` (debug), `CLI_LOG_LEVEL`, true `CLI_VERBOSE` (debug), TOML `log_level`, true TOML `verbose` (debug), then info. An explicit TOML `log_level = "info"` outranks TOML `verbose = true`. `CLI_VERBOSE` accepts only true, false, 1 and 0 after trimming whitespace. A false value disables TOML verbose while preserving its explicit filter.

The selected filter supports EnvFilter directives such as `warn,my_app=debug`. A blank or invalid filter and an invalid selected boolean exit with code 1 and identify their source on stderr. A higher-priority selection skips validation of overridden logging values. TOML syntax and field types are always checked during loading. See [CLI I/O and errors](../rust-cli-io-and-errors/SKILL.md).
