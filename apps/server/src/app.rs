//! Assemble the Laravel application and configure its process-level logging.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use anyhow::Result;
use laravel::{Application, config::Env, foundation::ApplicationBuilder};

use crate::{bounded_file, deployment, http::errors, logging, routes, serve::VoloServe};
{%- if laravel_database != "none" %}

laravel::db::migrations!(fn migrations = "../../database/migrations");
{%- endif %}
{%- if laravel_queue == "redis" and laravel_database != "none" %}

laravel::db::migrations!(fn queue_migrations = "database/queue-migrations");
{%- endif %}

/// Configure logging for a console or server process before Laravel installs its subscriber.
pub(crate) fn for_process() -> Result<ApplicationBuilder> {
    let env = Env::from_process();
    logging::check_legacy_config(&env)?;
    let file_filter = bounded_file::filter(&env);
{%- if traceway %}
    crate::traceway::prepare(&env)?;
{%- endif %}

    let app = configure(env)?;
{%- if traceway %}
    let app = app.with_logging(crate::traceway::install_layer);
    let app = app.booted(|app| async move {
{%- else %}
    let app = app.booted(|_| async {
{%- endif %}
        logging::check_legacy_variables()?;
{%- if traceway %}
        crate::traceway::start(app.config()).await?;
{%- endif %}
        Ok::<_, laravel::Error>(())
    });
    Ok(app.with_logging(move |layers, _| logging::install(layers, file_filter)))
}

/// Configure routes, commands and selected modules from an explicit environment.
pub(crate) fn configure(env: Env) -> Result<ApplicationBuilder> {
    let address = env
        .get::<SocketAddr>("SERVER_ADDR")
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 8080)));
    let public_url = env
        .get::<String>("APP_URL")
        .unwrap_or_else(|| default_app_url(address));
{%- if server_protobuf %}
    let protobuf_limit = env.get::<std::num::NonZeroUsize>("PB_MAX_REQUEST_BYTES");
{%- endif %}
{%- if server_http_client %}
    let http_client = crate::integrations::http_client::Client::from_env(&env)?;
{%- endif %}
    env.validate()?;

    let defaults = [
        ("APP_NAME", "{{ project-name }}"),
{%- if laravel_redis %}
        ("CACHE_STORE", "redis"),
{%- else %}
        ("CACHE_STORE", "memory"),
{%- endif %}
        ("QUEUE_CONNECTION", "{{ laravel_queue }}"),
{%- if laravel_database != "none" %}
        ("DB_CONNECTION", "{{ laravel_database }}"),
{%- endif %}
{%- if laravel_database == "sqlite" %}
        ("DATABASE_URL", "sqlite://database.sqlite?mode=rwc"),
{%- endif %}
{%- if laravel_session != "off" %}
        ("SESSION_DRIVER", "{{ laravel_session }}"),
{%- endif %}
    ];

    Ok(Application::configure()
        .with_envs(
            defaults
                .into_iter()
                .filter(|(key, _)| env.get::<String>(key).is_none()),
        )
        .replace_env(env)
        .with_env("APP_URL", public_url)
        .with_config(move |config, _| {
            config.server.host = address.ip().to_string();
            config.server.port = address.port();
        })
        .with_config(deployment::configure)
{%- if server_http_client %}
        .with_services(move |services| {
            services.instance(http_client);
        })
{%- endif %}
{%- if laravel_database != "none" %}
        .with_migrations(migrations())
{%- endif %}
{%- if laravel_queue == "redis" and laravel_database != "none" %}
        .with_migrations(queue_migrations())
{%- elsif laravel_queue == "redis" %}
        .with_config(|config, _| {
            config.queue.failed = laravel::config::queue::FailedJobs::Discard;
        })
{%- endif %}
{%- if laravel_views %}
        .with_views(|views, _| {
            views.namespace("server", laravel::embed!("resources/views"));
        })
{%- endif %}
        .with_middleware(|config, _| {
            config.prepend(errors::RenderApiErrors);
        })
        .with_errors(|config, _| {
            config.respond(errors::capture);
        })
{%- if server_protobuf %}
        .with_routing(move |routing, _| routes::register(routing, protobuf_limit))
{%- else %}
        .with_routing(|routing, _| routes::register(routing))
{%- endif %}
        .with_commands(|commands, _| {
            commands.add::<VoloServe>();
        }))
}

/// Build the router used by the HTTP listener, including API errors and request IDs.
pub(crate) fn router(app: Application) -> axum::Router {
    errors::wrap(app.into_router())
}

fn default_app_url(address: SocketAddr) -> String {
    let ip = match address.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    format!("http://{}", SocketAddr::new(ip, address.port()))
}

#[cfg(test)]
mod tests {
    use laravel::testing::MakesHttpRequests;

    use super::*;

    #[tokio::test]
    async fn serves_the_configured_routes_without_a_listener() -> Result<()> {
        let base_path = tempfile::tempdir()?;
        let env = Env::from_iter([
            ("APP_BASE_PATH", base_path.path().to_string_lossy().as_ref()),
            ("APP_ENV", "testing"),
            ("APP_VERSION", "v1.2.3-test"),
            ("CACHE_STORE", "memory"),
            ("QUEUE_CONNECTION", "sync"),
            ("SESSION_DRIVER", "memory"),
            ("OTEL_SDK_DISABLED", "true"),
        ]);
        let app = configure(env)?.try_create()?;

        app.get("/health").await.assert_ok().assert_see("ok");
        app.get("/api/version")
            .await
            .assert_ok()
            .assert_see("v1.2.3-test");
        app.get("/version").await.assert_not_found();
        Ok(())
    }
}
