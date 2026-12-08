//! Deployment identity shared by the version endpoint and telemetry.

use laravel::config::{Config, Env};

pub(crate) struct Deployment {
    pub(crate) version: String,
{%- if traceway %}
    pub(crate) environment: String,
{%- endif %}
}

pub(crate) fn configure(config: &mut Config, env: &Env) {
    use {{ project-name | replace: "-", "_" }}_core::VERSION;

    let version = env.get::<String>("APP_VERSION");
    let version = version
        .as_deref()
        .and_then(nonblank)
        .or_else(|| option_env!("APP_BUILD_VERSION").and_then(nonblank))
        .unwrap_or(VERSION);
{%- if traceway %}
    let attributes = &mut config.opentelemetry.resource_attributes;
    let mut resolve = |key: &str, fallback: &str| {
        let value = attributes.entry(key.to_owned()).or_default();
        if nonblank(value).is_none() {
            fallback.clone_into(value);
        }
        value.clone()
    };
    let version = resolve("service.version", version);
    let environment = resolve("deployment.environment.name", config.app.env.as_str());
    config.set(Deployment {
        version,
        environment,
    });
{%- else %}
    config.set(Deployment {
        version: version.to_owned(),
    });
{%- endif %}
}

fn nonblank(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()).then_some(value)
}
