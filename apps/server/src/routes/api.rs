//! Stateless endpoints under Laravel's /api prefix.

use laravel::routing::Router;

use crate::http::handlers::version;

pub(super) fn register(routes: &mut Router) {
    routes.get("/version", version::show);
}
