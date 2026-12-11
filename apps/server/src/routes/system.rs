//! Endpoints registered without the API prefix or the web middleware group.

use laravel::routing::Router;

use crate::http::handlers::system;

pub(super) fn register(routes: &mut Router) {
    routes.get("/health", system::health);
    routes.get("/stream", system::stream);
{%- if laravel_views %}
    routes.get("/preview", system::preview);
{%- endif %}
}
