//! Health, streaming and preview responses.

use std::{
    future::{Ready, ready},
    time::Duration,
};

use laravel::http::Streamed;

pub(crate) fn health() -> Ready<&'static str> {
    ready("ok")
}

pub(crate) fn stream() -> Ready<Streamed> {
    ready(Streamed::channel(|sender| async move {
        sender.send("first\n").await?;
        tokio::time::sleep(Duration::from_secs(4)).await;
        sender.send("last\n").await?;
        Ok(())
    }))
}
{%- if laravel_views %}

pub(crate) fn preview() -> Ready<laravel::view::View> {
    ready(laravel::view::view("server::welcome", ()))
}
{%- endif %}
