---
name: testing-rust-cli
description: Use when writing black-box tests for the generated apps/cli binary, including command output, config failures, exit status, shell integration, and signals.
---

# CLI integration tests

Use the [existing assert_cmd tests](../../../apps/cli/tests/integration_test.rs) as the entry point. The Cargo package has a `-cli` suffix and the executable takes the generated project name. Use the existing `cargo_bin_cmd!` invocation to select the binary. Run the integration target from the generated workspace root.

```sh
cargo test --manifest-path apps/cli/Cargo.toml --test integration_test
```

The Rust tests cover help and version. For logging changes, build the CLI and run [the process-level suite](../../../apps/cli/tests/logging_contract.py) on Linux or macOS. Pass the actual generated binary path:

```sh
python3 apps/cli/tests/logging_contract.py target/debug/<project-name>
```

It exercises the filter precedence matrix, invalid selected values, malformed files, completions, JSON records, forced colors and independent stdout/stderr redirection with real PTYs. The `.trycmd` examples in `apps/cli/tests/cmd/` have no runner.

| Exercise | Assertion |
| --- | --- |
| `run --name demo` | Check exit 0 and the name on the `Config:` result line. At INFO level the name also appears in a log. |
| Unknown argument | Check exit 2 and a clap diagnostic on stderr. |
| Invalid config file | Write malformed TOML to an isolated config directory. Check exit 1 and a parse diagnostic on stderr. Exercise invalid environment values separately. |
| New subcommand | Check a handler-specific result or side effect, its help, and its actual shell-completion candidates. |
| Logging, colors, or signals | Capture the two streams separately. Use a pseudo-terminal for interactive behavior. For Unix signal tests, wait for an observable ready event and bound the child lifetime. |

Give each test child a known environment. Remove inherited `CLI_NAME`, `CLI_DESCRIPTION`, `CLI_VERBOSE`, `CLI_LOG_LEVEL`, `CLICOLOR_FORCE`, and `NO_COLOR`. Set `RUST_LOG=info` when asserting INFO output or waiting for the configuration-loaded event before sending a signal. For filter and color tests, override the relevant variables on that child.

Use an isolated config directory for every test that loads settings. Point `XDG_CONFIG_HOME` at an absolute temporary directory on Linux. On macOS, use the child process's temporary home with `Library/Application Support`. Windows resolves the roaming application-data known folder. Run the binary there with an isolated user profile, or first extract a loader that accepts a path and test it with a temporary file.

Check [configuration precedence](../rust-cli-configuration/SKILL.md) and [output and signal behavior](../rust-cli-io-and-errors/SKILL.md) when choosing the expected result. Assert stable message content and statuses across platforms, and scope native signal assertions to Unix.
