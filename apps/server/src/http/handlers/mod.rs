//! Request handlers used by the Laravel route files.
{%- if server_protobuf %}
pub(crate) mod protobuf;
{%- endif %}
{%- if laravel_session != "off" %}
pub(crate) mod session;
{%- endif %}
pub(crate) mod system;
pub(crate) mod version;
