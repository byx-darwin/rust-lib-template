#[cfg(test)]
use std::net::SocketAddr;
use std::{
    collections::BTreeMap,
    fmt,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::Duration,
};

use laravel::config::Env;
use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, Visitor},
};
use url::{Host, Url};

use super::ClientError;

const BODY_LIMIT: usize = 256 * 1024;
pub(super) const PROCESS_LIMIT: usize = 16;
const UPSTREAM_LIMIT: usize = 4;

/// Bounds and propagation settings for a registered upstream.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpstreamSettings {
    pub(super) max_in_flight: usize,
    pub(super) request_bytes: usize,
    pub(super) response_bytes: usize,
    pub(super) headers_timeout_ms: u64,
    pub(super) attempt_timeout_ms: u64,
    pub(super) total_timeout_ms: u64,
    pub(super) forward_request_id: bool,
    pub(super) forward_traceparent: bool,
}

impl Default for UpstreamSettings {
    fn default() -> Self {
        Self {
            max_in_flight: UPSTREAM_LIMIT,
            request_bytes: BODY_LIMIT,
            response_bytes: BODY_LIMIT,
            headers_timeout_ms: 3_000,
            attempt_timeout_ms: 3_000,
            total_timeout_ms: 10_000,
            forward_request_id: false,
            forward_traceparent: false,
        }
    }
}

impl UpstreamSettings {
    /// Set application-specific request and response byte limits.
    #[must_use]
    pub const fn with_body_limits(mut self, request: usize, response: usize) -> Self {
        self.request_bytes = request;
        self.response_bytes = response;
        self
    }

    const fn is_valid(self) -> bool {
        self.max_in_flight > 0
            && self.max_in_flight <= UPSTREAM_LIMIT
            && self.request_bytes > 0
            && self.request_bytes <= BODY_LIMIT
            && self.response_bytes > 0
            && self.response_bytes <= BODY_LIMIT
            && self.headers_timeout_ms > 0
            && self.headers_timeout_ms <= self.total_timeout_ms
            && self.attempt_timeout_ms > 0
            && self.attempt_timeout_ms <= 3_000
            && self.attempt_timeout_ms <= self.total_timeout_ms
            && self.total_timeout_ms <= 10_000
    }

    pub(super) const fn total_timeout(self) -> Duration {
        Duration::from_millis(self.total_timeout_ms)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvUpstream {
    url: String,
    #[serde(default)]
    settings: UpstreamSettings,
}

struct UniqueUpstreams(BTreeMap<String, EnvUpstream>);

impl<'de> Deserialize<'de> for UniqueUpstreams {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UpstreamMap;

        impl<'de> Visitor<'de> for UpstreamMap {
            type Value = UniqueUpstreams;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("upstream settings with unique aliases")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<UniqueUpstreams, M::Error> {
                let mut entries = BTreeMap::new();
                while let Some((alias, settings)) = map.next_entry()? {
                    if entries.insert(alias, settings).is_some() {
                        return Err(de::Error::custom("duplicate HTTP upstream alias"));
                    }
                }
                Ok(UniqueUpstreams(entries))
            }
        }

        deserializer.deserialize_map(UpstreamMap)
    }
}

/// An operator-configured HTTPS upstream with an exact origin.
pub struct Upstream {
    pub(super) name: String,
    pub(super) base: Url,
    pub(super) settings: UpstreamSettings,
    #[cfg(test)]
    pub(super) fixture: Option<SocketAddr>,
    #[cfg(test)]
    pub(super) fixture_ca: Option<Vec<u8>>,
}

impl fmt::Debug for Upstream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Upstream")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Upstream {
    /// Validate and register the public HTTPS base URL for an application integration.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid identifier, URL, or resource limit.
    pub fn new(
        name: &str,
        base_url: &str,
        settings: UpstreamSettings,
    ) -> Result<Self, ClientError> {
        if base_url.len() > 1024 || base_url.bytes().any(|byte| byte.is_ascii_control()) {
            return Err(ClientError::Configuration);
        }
        let base = Url::parse(base_url).map_err(|_| ClientError::Configuration)?;
        let public_domain = matches!(base.host(), Some(Host::Domain(domain))
            if domain.contains('.') && !domain.ends_with('.') && !matches!(domain.rsplit_once('.'), Some((_, "localhost" | "local"))));
        if !identifier(name)
            || !settings.is_valid()
            || base.scheme() != "https"
            || !public_domain
            || base.port() == Some(0)
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(ClientError::Configuration);
        }
        Ok(Self {
            name: name.to_owned(),
            base,
            settings,
            #[cfg(test)]
            fixture: None,
            #[cfg(test)]
            fixture_ca: None,
        })
    }

    pub(super) fn from_env(env: &Env) -> Result<Vec<Self>, ClientError> {
        let Some(raw) = env.get::<String>("HTTP_CLIENT_UPSTREAMS") else {
            return Ok(Vec::new());
        };
        if raw.len() > 32 * 1024 {
            return Err(ClientError::Configuration);
        }
        let UniqueUpstreams(entries) =
            serde_json::from_str(&raw).map_err(|_| ClientError::Configuration)?;
        entries
            .into_iter()
            .map(|(name, entry)| Self::new(&name, &entry.url, entry.settings))
            .collect()
    }

    #[cfg(test)]
    pub(super) fn fixture(
        name: &str,
        address: SocketAddr,
        settings: UpstreamSettings,
    ) -> Result<Self, ClientError> {
        let mut upstream = Self::new(name, "https://example.test", settings)?;
        upstream.base =
            Url::parse(&format!("http://{address}")).map_err(|_| ClientError::Configuration)?;
        upstream.fixture = Some(address);
        Ok(upstream)
    }
}

pub(super) fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 48
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(address) => public_ipv4(address),
        IpAddr::V6(address) => address
            .to_ipv4_mapped()
            .map_or_else(|| public_ipv6(address), public_ipv4),
    }
}

fn public_ipv4(address: Ipv4Addr) -> bool {
    // Exclude special-use ranges, including private, shared, link-local and multicast.
    !matches!(
        address.octets(),
        [0 | 10 | 127 | 224..=255, ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 0, 0 | 2, _]
            | [192, 88, 99, _]
            | [192, 168, ..]
            | [198, 18 | 19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
    )
}

fn public_ipv6(address: Ipv6Addr) -> bool {
    let [prefix, second, ..] = address.segments();
    (0x2000..=0x3fff).contains(&prefix)
        && !matches!(prefix, 0x2002 | 0x3ffe | 0x3fff)
        && !(prefix == 0x2001 && (second <= 0x01ff || second == 0x0db8))
}
