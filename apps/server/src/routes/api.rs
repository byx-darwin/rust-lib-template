//! Stateless endpoints under Laravel's /api prefix.

use laravel::routing::Router;

use crate::http::handlers::version;

pub(super) fn register(routes: &mut Router) {
    routes.get("/version", version::show);
{%- if server_protobuf %}
    routes
        .post("/payload-length", crate::http::handlers::protobuf::json)
        .middleware(crate::http::errors::PublicValidationFields(&["data"]));
{%- endif %}
}
