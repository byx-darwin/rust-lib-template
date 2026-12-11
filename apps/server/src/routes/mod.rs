//! Register route files with their Laravel middleware groups.

mod api;
mod system;
{%- if laravel_session != "off" %}
mod web;
{%- endif %}

use laravel::routing::Routing;

pub(super) fn register(routing: &mut Routing) {
    routing.routes(system::register);
    routing.api(api::register);
{%- if laravel_session != "off" %}
    routing.web(web::register);
{%- endif %}
}
