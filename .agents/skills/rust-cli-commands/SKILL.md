---
name: rust-cli-commands
description: Use when adding or changing clap subcommands, arguments, help, version output, or shell completions in apps/cli.
---

# CLI commands

Start with the [clap definitions and dispatch](../../../apps/cli/src/main.rs) and the [run handler](../../../apps/cli/src/commands/run.rs). Keep argument parsing, console output, and exit status in the CLI. Put reusable domain operations and validation in `crates/core` when callers need the same behavior.

1. Define the command's arguments next to its handler, export the module from `apps/cli/src/commands/mod.rs`, and register the variant in `Commands`. Use the help text to tell callers what the command does and where its result goes.
2. Wire the variant to its handler. The starter handles completions synchronously before starting Tokio. Its async dispatcher returns success for every variant other than `Run`. When extending it, use exhaustive dispatch so a missing handler is visible at compile time.
3. Check the command tree used by [shell completion](../../../apps/cli/src/commands/completions.rs). Parsing adds the version string at runtime, while completion currently rebuilds the derive-generated tree. If changing either, compare actual candidates for Bash, Zsh, and Fish against the public options.

Run these examples from the generated workspace root.

```sh
cargo run --manifest-path apps/cli/Cargo.toml -- run --help
cargo run --manifest-path apps/cli/Cargo.toml -- run --name demo
cargo run --manifest-path apps/cli/Cargo.toml -- completions bash
```

Exercise each new command and assert its own output or side effect. A help entry and exit code zero can both occur with an unwired handler. Keep help, version, and completion usable with a broken application config. See [CLI integration tests](../testing-rust-cli/SKILL.md).
