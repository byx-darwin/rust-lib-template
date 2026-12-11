//! Register route files with their Laravel middleware groups.

mod api;
mod system;
{%- if laravel_session != "off" %}
mod web;
{%- endif %}

use laravel::routing::Routing;

pub(super) fn register(routing: &mut Routing{%- if server_protobuf %}, protobuf_limit: Option<std::num::NonZeroUsize>{%- endif %}) {
    routing.routes(system::register);
    routing.api(api::register);
{%- if server_protobuf %}
    routing.routes(move |routes| {
        use crate::http::handlers::protobuf;

        let route = routes.post("/pb/payload-length", protobuf::binary);
        if let Some(limit) = protobuf_limit {
            route.middleware(laravel::http::middleware::LimitBody::bytes(limit.get()));
        }
    });
{%- endif %}
{%- if laravel_session != "off" %}
    routing.web(web::register);
{%- endif %}
}
{%- if server_protobuf %}

pub(super) fn is_protobuf_route(request: &laravel::http::Request) -> bool {
    request.current_route().is_some() && request.resembles("pb/*")
}
{%- endif %}
