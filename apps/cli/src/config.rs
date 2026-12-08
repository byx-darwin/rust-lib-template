//! Layered configuration management.
//!
//! Configuration is loaded from multiple sources in priority order
//! (lowest to highest):
//! 1. Code defaults
//! 2. XDG config file (`TOML` format)
//! 3. Environment variables (`CLI_` prefix)

use miette::{IntoDiagnostic, Result, WrapErr, miette};
use serde::{Deserialize, Serialize};
use tracing_subscriber::EnvFilter;

/// Maximum length for the config name field.
const MAX_NAME_LEN: usize = 256;
/// Maximum length for the description field.
const MAX_DESCRIPTION_LEN: usize = 4096;

/// CLI application configuration loaded from layered sources.
///
/// Fields marked `#[serde(default)]` fall back to [`Default`] when
/// the config file omits them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CliConfig {
    /// Application name (used to construct the core [`Config`]).
    pub name: String,
    /// Optional description for the current run.
    pub description: Option<String>,
    /// Enable verbose / debug output.
    pub verbose: bool,
    /// Tracing-filter log level (e.g. `info`, `debug`, `trace`).
    pub log_level: Option<String>,
}

impl Default for CliConfig {
    fn default() -> Self {
        Self {
            name: default_name(),
            description: None,
            verbose: false,
            log_level: None,
        }
    }
}

impl CliConfig {
    /// Validate the loaded name and description before command-line overrides.
    fn validate(&self) -> Result<()> {
        if self.name.is_empty() {
            return Err(miette!("config name must not be empty"));
        }
        if self.name.len() > MAX_NAME_LEN {
            return Err(miette!("config name exceeds max length of {MAX_NAME_LEN}B"));
        }
        if let Some(ref desc) = self.description
            && desc.len() > MAX_DESCRIPTION_LEN
        {
            return Err(miette!(
                "config description exceeds max length of {MAX_DESCRIPTION_LEN}B"
            ));
        }
        Ok(())
    }

    /// Load configuration from all layers.
    ///
    /// Layers are applied in order: code defaults, then `XDG` config
    /// file (`{{ project-name }}/config.toml` under the user's config
    /// directory), and finally environment variables with the `CLI_`
    /// prefix.
    ///
    /// # Errors
    ///
    /// Returns an error if the config file exists but cannot be read
    /// or contains invalid `TOML`.
    #[allow(
        clippy::disallowed_methods,
        reason = "Sync FS access at startup before async runtime is created"
    )]
    pub fn load() -> Result<Self> {
        // NOTE: Replace `CLI_` with your tool's env var prefix (e.g., `MYTOOL_`).
        // Search for CLI_ in this file and replace all occurrences.
        let mut config = Self::default();

        // Layer 1: XDG config file
        if let Some(config_dir) = dirs::config_dir() {
            let config_file = config_dir.join("{{ project-name }}").join("config.toml");

            if config_file
                .try_exists()
                .into_diagnostic()
                .wrap_err_with(|| {
                    format!("Failed to locate config file: {}", config_file.display())
                })?
            {
                const MAX_CONFIG_SIZE: u64 = 1_048_576; // 1 MB

                let metadata = std::fs::metadata(&config_file)
                    .map_err(|e| miette!("failed to read config file metadata: {e}"))?;
                if metadata.len() > MAX_CONFIG_SIZE {
                    return Err(miette!("config file exceeds max size of 1 MB"));
                }

                let content = std::fs::read_to_string(&config_file)
                    .into_diagnostic()
                    .wrap_err_with(|| {
                        format!("Failed to read config file: {}", config_file.display())
                    })?;

                if !content.trim().is_empty() {
                    config = toml::from_str(&content)
                        .into_diagnostic()
                        .wrap_err("Failed to parse config file")?;
                }
            }
        }

        // Layer 2: Environment variables (CLI_ prefix)
        if let Ok(val) = std::env::var("CLI_NAME") {
            config.name = val;
        }
        if let Ok(val) = std::env::var("CLI_DESCRIPTION") {
            config.description = Some(val);
        }
        config.validate()?;

        Ok(config)
    }

    /// Resolve the selected logging source. Read lower-priority settings only as needed.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic naming the source when its selected value is invalid.
    pub fn log_filter(&self, verbose_flag: bool) -> Result<EnvFilter> {
        if let Some(value) = log_env("RUST_LOG")? {
            return parse_filter("RUST_LOG", &value);
        }
        if verbose_flag {
            return Ok(EnvFilter::new("debug"));
        }
        if let Some(value) = log_env("CLI_LOG_LEVEL")? {
            return parse_filter("CLI_LOG_LEVEL", &value);
        }
        let file_verbose = match log_env("CLI_VERBOSE")?.as_deref().map(str::trim) {
            Some("true" | "1") => return Ok(EnvFilter::new("debug")),
            Some("false" | "0") => false,
            None => self.verbose,
            Some(_) => return Err(miette!("CLI_VERBOSE must be true, false, 1 or 0")),
        };
        if let Some(value) = &self.log_level {
            return parse_filter("TOML log_level", value);
        }
        Ok(EnvFilter::new(if file_verbose { "debug" } else { "info" }))
    }
}

fn default_name() -> String {
    "{{ project-name }}".to_string()
}

fn log_env(name: &str) -> Result<Option<String>> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(miette!("{name} must contain valid Unicode")),
    }
}

fn parse_filter(source: &str, value: &str) -> Result<EnvFilter> {
    if value.trim().is_empty() {
        return Err(miette!("{source} must contain a nonempty tracing filter"));
    }
    EnvFilter::try_new(value).map_err(|error| miette!("Invalid {source} filter: {error}"))
}
