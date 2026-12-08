//! Laravel application entry point served by Volo-HTTP.

#![allow(
    clippy::multiple_crate_versions,
    reason = "Laravel and Volo use different versions of transitive dependencies"
)]

mod bounded_file;
mod deployment;
mod logging;
pub mod order_logging;
{%- if traceway %}
mod traceway;
{%- endif %}
mod volo_adapter;

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    process::ExitCode,
};

use anyhow::{Context, Error, Result};
use laravel::{
    Application, config::Env, console::Console, foundation::ApplicationBuilder, http::Streamed,
};
use tokio::net::TcpListener;
use volo::net::DefaultIncoming;
use volo_http::server::Server;
{%- if laravel_database != "none" %}

laravel::db::migrations!(fn migrations = "../../database/migrations");
{%- endif %}
{%- if laravel_queue == "redis" and laravel_database != "none" %}

laravel::db::migrations!(fn queue_migrations = "database/queue-migrations");
{%- endif %}

fn main() -> Result<ExitCode> {
    let env = Env::from_process();
    let address = env
        .get::<SocketAddr>("SERVER_ADDR")
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 8080)));
    let public_url = env
        .get::<String>("APP_URL")
        .unwrap_or_else(|| default_app_url(address));
    logging::check_legacy_config(&env)?;
    let file_filter = bounded_file::filter(&env);
{%- if traceway %}
    traceway::prepare(&env)?;
{%- endif %}
    env.validate()?;

    let result = application(env)
        .with_env("APP_URL", public_url)
        .with_config(move |config, _| {
            config.server.host = address.ip().to_string();
            config.server.port = address.port();
        })
{%- if traceway %}
        .with_logging(traceway::install_layer)
        .booted(|app| async move {
{%- else %}
        .booted(|_| async {
{%- endif %}
            logging::check_legacy_variables()?;
{%- if traceway %}
            traceway::start(app.config()).await?;
{%- endif %}
            Ok::<_, laravel::Error>(())
        })
        .with_logging(move |layers, _| logging::install(layers, file_filter))
        .with_commands(|commands, _| {
            commands.add::<VoloServe>();
        })
        .run();
{%- if traceway %}
    traceway::shutdown();
{%- endif %}
    Ok(result)
}

fn default_app_url(address: SocketAddr) -> String {
    let ip = match address.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    format!("http://{}", SocketAddr::new(ip, address.port()))
}

fn application(env: Env) -> ApplicationBuilder {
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

    Application::configure()
        .with_envs(
            defaults
                .into_iter()
                .filter(|(key, _)| env.get::<String>(key).is_none()),
        )
        .replace_env(env)
        .with_config(deployment::configure)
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
        .with_routing(|routing, config| {
            let version = config.section::<deployment::Deployment>().version.clone();

            routing.routes(|routes| {
                routes.get("/health", || async { "ok" });
                routes.get("/stream", || async { streamed_response() });
{%- if laravel_views %}
                routes.get("/preview", || async {
                    laravel::view::view("server::welcome", ())
                });
{%- endif %}
            });
            routing.api(move |routes| {
                routes.get("/version", move || std::future::ready(version.clone()));
            });
{%- if laravel_session != "off" %}
            routing.web(|routes| {
                routes.get(
                    "/session",
                    |session: laravel::session::Session| async move { session_counter(&session) },
                );
            });
{%- endif %}
        })
}

/// Serve the Laravel application through Volo-HTTP.
#[derive(clap::Parser)]
#[command(name = "serve")]
struct VoloServe {
    /// Override the listener host from `SERVER_ADDR`.
    #[arg(long)]
    host: Option<String>,
    /// Override the listener port from `SERVER_ADDR`.
    #[arg(long)]
    port: Option<u16>,
}

#[laravel::console::command(long_running)]
impl VoloServe {
    async fn handle(self, app: &Application, console: &mut Console) -> laravel::Result<()> {
{%- if laravel_session != "off" %}
        app.encrypter()
            .context("set APP_KEY before serving Web sessions")?;
{%- endif %}
        let _file_guard = bounded_file::start(app.config())?;
        let config = &app.config().server;
        let host = self.host.as_deref().unwrap_or(&config.host);
        let port = self.port.unwrap_or(config.port);
        let listener = TcpListener::bind((host, port))
            .await
            .with_context(|| format!("failed to listen on {host} port {port}"))?;
        console.line(format!("Listening on {}", listener.local_addr()?));

        let result = Server::new(volo_adapter::LaravelService(app.clone().into_router()))
            .run(DefaultIncoming::from(listener))
            .await;
        result
            .map_err(Error::from_boxed)
            .context("Volo-HTTP server failed")?;
        Ok(())
    }
}

fn streamed_response() -> Streamed {
    Streamed::channel(|sender| async move {
        sender.send("first\n").await?;
        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        sender.send("last\n").await?;
        Ok(())
    })
}

{%- if laravel_session != "off" %}
fn session_counter(session: &laravel::session::Session) -> String {
    let visits = session
        .get::<u32>("visits")
        .unwrap_or_default()
        .saturating_add(1);
    session.put("visits", visits);
    format!("visits={visits}")
}
{%- endif %}
