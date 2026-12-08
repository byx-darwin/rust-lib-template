//! {{ project-name }} CLI entrypoint.
//!
//! Provides a subcommand-based CLI with:
//! - TTY-aware tracing (human-readable for terminals, JSON for pipes)
//! - `NO_COLOR` / `CLICOLOR_FORCE` support
//! - SIGPIPE reset on Unix for clean pipe-exit behaviour
//! - Graceful shutdown via `tokio::signal`
//! - Top-level error display with `miette` formatting

/// Build metadata embedded in the CLI version output.
#[allow(
    clippy::allow_attributes_without_reason,
    reason = "The built crate generates unannotated dead_code allowances"
)]
pub mod built_info {
    include!(concat!(env!("OUT_DIR"), "/built.rs"));
}

mod commands;
mod config;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use commands::{completions::Shell, run::RunArgs};
use config::CliConfig;
use is_terminal::IsTerminal;
use miette::{IntoDiagnostic, WrapErr};
use tracing_subscriber::EnvFilter;

fn main() -> std::process::ExitCode {
    // Reset SIGPIPE on Unix so broken pipes exit cleanly
    #[cfg(unix)]
    reset_sigpipe();

    // Build version string: pkg version + short git hash
    let git_hash = built_info::GIT_COMMIT_HASH_SHORT.unwrap_or("unknown");
    let version = format!("{} (git: {})", built_info::PKG_VERSION, git_hash);

    // Parse CLI arguments with the runtime-computed version
    let matches = match Cli::command().version(version).try_get_matches() {
        Ok(m) => m,
        Err(e) => e.exit(),
    };

    let cli = match Cli::from_arg_matches(&matches) {
        Ok(c) => c,
        Err(e) => e.exit(),
    };

    let args = match cli.command {
        Commands::Completions { shell } => return commands::completions::generate::<Cli>(&shell),
        Commands::Run(args) => args,
    };

    match run(args, cli.verbose) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e:?}");
            std::process::ExitCode::from(1)
        }
    }
}

fn run(args: RunArgs, verbose: bool) -> miette::Result<()> {
    let config = CliConfig::load()?;
    init_tracing(config.log_filter(verbose)?);
    let runtime = tokio::runtime::Runtime::new()
        .into_diagnostic()
        .wrap_err("Failed to create async runtime")?;
    runtime.block_on(async_main(args, config))
}

/// Async entry point that wires graceful shutdown into the main flow.
async fn async_main(args: RunArgs, config: CliConfig) -> miette::Result<()> {
    tokio::select! {
        result = commands::run::run(args, config) => result,
        () = async {
            match tokio::signal::ctrl_c().await {
                Ok(()) => tracing::info!("Received shutdown signal, exiting gracefully"),
                Err(e) => tracing::warn!("Failed to install Ctrl+C handler: {e}"),
            }
        } => {
            Ok(())
        }
    }
}

/// Initialize the `tracing-subscriber` with TTY-aware output.
///
/// - **TTY (terminal)**: human-readable output. ANSI colours are enabled unless `NO_COLOR` is set.
/// - **Pipe / redirect**: JSON-formatted output for machine consumption, unless `CLICOLOR_FORCE` is
///   set (non-zero), which forces human-readable output with colour.
/// - `NO_COLOR` always disables ANSI escape sequences regardless of output target or
///   `CLICOLOR_FORCE`.
fn init_tracing(env_filter: EnvFilter) {
    let is_tty = std::io::stderr().is_terminal();
    let no_color = std::env::var("NO_COLOR").is_ok();
    let force_color = std::env::var("CLICOLOR_FORCE").is_ok_and(|value| value != "0");

    let use_json = !is_tty && !force_color;
    let use_ansi = !no_color && (is_tty || force_color);

    let formatter = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(env_filter);
    if use_json {
        formatter.json().init();
    } else {
        formatter.with_ansi(use_ansi).with_target(false).init();
    }
}

/// Reset `SIGPIPE` to the default handler so the process exits
/// cleanly when the output pipe is broken, instead of panicking
/// with an `EPIPE` error.
///
/// This is a well-established pattern for CLI tools (used by
/// ripgrep, fd, bat, and others).
#[cfg(unix)]
fn reset_sigpipe() {
    #[allow(
        unsafe_code,
        reason = "SIGPIPE reset is a well-established pattern for CLI tools (ripgrep, fd, bat)"
    )]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

/// {{ project-name }} command-line interface.
#[derive(Debug, Parser)]
#[command(name = "{{ project-name }}")]
#[command(about = "{{ project-name }} CLI tool")]
#[command(author)]
struct Cli {
    /// Enable verbose output.
    #[arg(short, long, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Commands,
}

/// Available subcommands.
#[derive(Debug, Subcommand)]
enum Commands {
    /// Run the main application workflow.
    Run(RunArgs),

    /// Generate shell completion scripts.
    #[command(hide = true)]
    Completions {
        #[arg(value_enum)]
        shell: Shell,
    },
}
