//! Request handlers used by the Laravel route files.
{%- if laravel_session != "off" %}
pub(crate) mod session;
{%- endif %}
pub(crate) mod system;
pub(crate) mod version;
