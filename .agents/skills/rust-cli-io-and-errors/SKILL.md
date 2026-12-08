---
name: rust-cli-io-and-errors
description: Use when defining stdout and stderr, rendering diagnostics or color, or handling exit codes, Ctrl+C, and closed pipes in apps/cli.
---

# CLI I/O and errors

Define what a caller receives on stdout, what an operator sees on stderr, and what the exit status means. Follow a result from the [command handler](../../../apps/cli/src/commands/run.rs) through the [binary entry point](../../../apps/cli/src/main.rs). Keep domain errors in the owning library and add user-facing context at the CLI boundary.

**Output.** For scriptable commands, reserve stdout for the result and send logs and diagnostics to stderr. In the starter, `run` prints its result with `println!`, and the tracing subscriber also uses its default stdout writer. With both streams captured, `RUST_LOG=info`, and `CLICOLOR_FORCE` unset, stdout contains JSON log records and a `Config:` result line. At `RUST_LOG=warn`, a successful run emits only the result. When implementing stream separation, set the writer on both tracing formatters and select the format using the terminal status of that writer.

Check stdout and stderr independently. Cover redirected output with an interactive stderr as well as two redirected streams. The starter chooses JSON when stderr is redirected unless `CLICOLOR_FORCE` requests human-readable logging. `NO_COLOR` suppresses ANSI in that text format. Keep generated completion scripts free of diagnostics.

**Exit status.** Success returns 0, runtime or configuration errors return 1, and clap usage errors return 2. The [CLI conventions](../../../docs/cli-patterns.md#exit-codes) specify 130 for an interrupted command. The starter's installed Ctrl+C handler currently returns success. When implementing the documented interruption behavior, send the signal after the command begins work and verify that it exits with 130 before emitting a completed result.

On Unix the starter restores the default SIGPIPE disposition. To test a closed output pipe, close its read end and inspect the writer process's termination signal. Keep Ctrl+C and broken-pipe tests distinct. See [CLI integration tests](../testing-rust-cli/SKILL.md).
