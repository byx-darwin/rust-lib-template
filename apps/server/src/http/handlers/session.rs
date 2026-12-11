//! Count visits within a single web session.

use laravel::session::Session;

pub(crate) fn count_visit(session: &Session) -> String {
    let visits = session
        .get::<u32>("visits")
        .unwrap_or_default()
        .saturating_add(1);
    session.put("visits", visits);
    format!("visits={visits}")
}
