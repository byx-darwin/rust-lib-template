//! Endpoints that use Laravel's web middleware and session cookies.

use laravel::{routing::Router, session::Session};

use crate::http::handlers::session;

pub(super) fn register(routes: &mut Router) {
    routes.get("/session", |session: Session| async move {
        session::count_visit(&session)
    });
}
