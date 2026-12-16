use std::{error::Error, fmt, io, net::SocketAddr};

use bytes::{Bytes, BytesMut};
use hickory_resolver::net::NetError;
use http::{
    HeaderMap, HeaderValue, Method, Request, Response, Uri, Version,
    header::{ACCEPT, AUTHORIZATION, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, RETRY_AFTER},
};
use http_body_util::BodyExt;
use motore::service::Service;
use tokio::sync::Semaphore;
use url::Url;
use volo::{client::Apply, context::Context};
use volo_http::{
    body::Body,
    client::{Client as VoloClient, Target, dns::DnsResolver},
    context::ClientContext,
};

use super::{
    CallOptions, ClientError, Protocol, Representation, RetryAfter, Upstream, UpstreamSettings,
    config::public_address, dns::Dns, identifier,
};

const MAX_DNS_RESULTS: usize = 64;

pub(super) struct Endpoint {
    pub(super) base: Url,
    pub(super) settings: UpstreamSettings,
    pub(super) permits: Semaphore,
    resolver: Dns,
    client: VoloClient,
    #[cfg(test)]
    fixture: Option<SocketAddr>,
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Endpoint").finish_non_exhaustive()
    }
}

impl Endpoint {
    pub(super) fn new(upstream: Upstream) -> Result<Self, ClientError> {
        // Builder::new creates a default resolver eagerly. Check system DNS fallibly first.
        DnsResolver::try_default().map_err(|_| ClientError::Configuration)?;
        let resolver = Dns::from_system().map_err(|_| ClientError::Configuration)?;
        let mut builder = VoloClient::builder();
        // Volo 0.6 can detach a new dial when a pooled socket becomes ready. Never
        // offer a reusable socket to another request until Volo makes that race cancellable.
        builder.set_max_idle_per_host(0);
        // Keep Volo's own timeout unset because its timeout layer logs the full URL.
        #[cfg(test)]
        if let Some(pem) = upstream.fixture_ca {
            let tls = volo::net::tls::TlsConnector::builder()
                .add_pem(pem)
                .build()
                .map_err(|_| ClientError::Configuration)?;
            builder.set_tls_config(tls);
        }
        let client = builder.build().map_err(|_| ClientError::Configuration)?;
        Ok(Self {
            base: upstream.base,
            settings: upstream.settings,
            permits: Semaphore::new(upstream.settings.max_in_flight),
            resolver,
            client,
            #[cfg(test)]
            fixture: upstream.fixture,
        })
    }

    async fn address(&self, attempt: usize) -> Result<SocketAddr, ClientError> {
        #[cfg(test)]
        if let Some(address) = self.fixture {
            return Ok(address);
        }
        let hostname = self.base.host_str().ok_or(ClientError::Configuration)?;
        let port = self
            .base
            .port_or_known_default()
            .ok_or(ClientError::Configuration)?;
        let answers = self
            .resolver
            .lookup(hostname)
            .await
            .map_err(|error| match error {
                NetError::Timeout => ClientError::Timeout,
                _ => transport_error(&error),
            })?;
        let answers = checked_addresses(answers.iter().map(|ip| SocketAddr::new(ip, port)))?;
        answers
            .get((attempt - 1) % answers.len())
            .copied()
            .ok_or(ClientError::Destination)
    }

    pub(super) async fn request(
        &self,
        outbound: &OutboundRequest,
        attempt: usize,
    ) -> Result<Response<Body>, ClientError> {
        let address = self.address(attempt).await?;
        let mut context = ClientContext::new();
        Target::from_uri(&outbound.uri)
            .and_then(|target| target.apply(&mut context))
            .map_err(|_| ClientError::InvalidRequest)?;
        // A numeric peer bypasses Volo's DNS while its service name remains the original TLS host.
        context
            .rpc_info_mut()
            .callee_mut()
            .set_address(address.into());

        let mut request = Request::new(Body::from(outbound.body.clone()));
        *request.uri_mut() = outbound.uri.clone();
        *request.method_mut() = outbound.method.clone();
        *request.version_mut() = Version::HTTP_11;
        request.headers_mut().clone_from(&outbound.headers);
        self.client
            .call(&mut context, request)
            .await
            .map_err(|error| transport_error(&error))
    }

    pub(super) async fn read_response(
        &self,
        outbound: &OutboundRequest,
        response: Response<Body>,
    ) -> Result<Bytes, ClientError> {
        let (parts, mut body) = response.into_parts();
        if !parts.status.is_success() {
            return Err(ClientError::Status {
                status: parts.status,
                retry_after: parts.headers.get(RETRY_AFTER).and_then(RetryAfter::parse),
            });
        }

        let limit = self.settings.response_bytes;
        if let Some(protocol) = outbound.response_protocol {
            let actual = parts
                .headers
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(';').next())
                .map(str::trim);
            if !actual.is_some_and(|value| value.eq_ignore_ascii_case(protocol.media_type())) {
                return Err(ClientError::MediaType);
            }
            if parts
                .headers
                .get(CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<usize>().ok())
                .is_some_and(|length| length > limit)
            {
                return Err(ClientError::ResponseTooLarge);
            }
        }

        let mut data = BytesMut::new();
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|error| transport_error(&*error))?;
            if let Ok(chunk) = frame.into_data() {
                if chunk.len() > limit.saturating_sub(data.len()) {
                    return Err(ClientError::ResponseTooLarge);
                }
                data.extend_from_slice(&chunk);
            }
        }
        if outbound.response_protocol.is_some() == data.is_empty() {
            return Err(ClientError::Decode);
        }
        Ok(data.freeze())
    }
}

pub(super) fn checked_addresses(
    addresses: impl IntoIterator<Item = SocketAddr>,
) -> Result<Vec<SocketAddr>, ClientError> {
    let mut approved = Vec::new();
    for address in addresses {
        if approved.len() == MAX_DNS_RESULTS
            || matches!(address, SocketAddr::V6(address) if address.scope_id() != 0)
            || !public_address(address.ip())
        {
            return Err(ClientError::Destination);
        }
        approved.push(address);
    }
    if approved.is_empty() {
        return Err(ClientError::Destination);
    }
    Ok(approved)
}

pub(super) struct OutboundRequest {
    uri: Uri,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
    response_protocol: Option<Protocol>,
}

impl OutboundRequest {
    pub(super) fn new(
        url: &Url,
        method: Method,
        body: Option<Bytes>,
        representation: Representation,
        settings: UpstreamSettings,
        options: CallOptions<'_>,
    ) -> Result<Self, ClientError> {
        if body
            .as_ref()
            .is_some_and(|body| body.len() > settings.request_bytes)
        {
            return Err(ClientError::RequestTooLarge);
        }
        let mut headers = HeaderMap::new();
        // Disable HTTP/1 reuse before the driver can transfer a socket to a waiting
        // checkout. Volo checks the idle limit only after satisfying waiting calls.
        headers.insert(CONNECTION, HeaderValue::from_static("close"));
        if let Some(protocol) = representation.response() {
            headers.insert(ACCEPT, HeaderValue::from_static(protocol.media_type()));
        }
        if let Some(protocol) = representation.request()
            && body.is_some()
        {
            headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_static(protocol.media_type()),
            );
        }
        if let Some(value) = options.authorization {
            if value.as_bytes().len() > 4096 {
                return Err(ClientError::InvalidRequest);
            }
            let mut header = value.clone();
            header.set_sensitive(true);
            headers.insert(AUTHORIZATION, header);
        }
        if let Some(key) = options.idempotency_key {
            if !identifier(key) {
                return Err(ClientError::InvalidRequest);
            }
            let mut header = HeaderValue::from_str(key).map_err(|_| ClientError::InvalidRequest)?;
            header.set_sensitive(true);
            headers.insert("idempotency-key", header);
        }
        if let Some(request_id) = options
            .request_id
            .filter(|value| settings.forward_request_id && identifier(value))
        {
            headers.insert(
                "x-request-id",
                HeaderValue::from_str(request_id).map_err(|_| ClientError::InvalidRequest)?,
            );
        }
        if let Some(traceparent) = options
            .traceparent
            .filter(|value| settings.forward_traceparent && valid_traceparent(value))
        {
            headers.insert(
                "traceparent",
                HeaderValue::from_str(traceparent).map_err(|_| ClientError::InvalidRequest)?,
            );
        }
        Ok(Self {
            uri: url
                .as_str()
                .parse()
                .map_err(|_| ClientError::InvalidRequest)?,
            method,
            headers,
            body: body.unwrap_or_default(),
            response_protocol: representation.response(),
        })
    }
}

fn valid_traceparent(value: &str) -> bool {
    fn valid_hex(value: &str, len: usize) -> bool {
        value.len() == len
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    }
    let mut parts = value.split('-');
    parts.next() == Some("00")
        && parts
            .next()
            .is_some_and(|trace| valid_hex(trace, 32) && trace.bytes().any(|byte| byte != b'0'))
        && parts
            .next()
            .is_some_and(|parent| valid_hex(parent, 16) && parent.bytes().any(|byte| byte != b'0'))
        && parts.next().is_some_and(|flags| valid_hex(flags, 2))
        && parts.next().is_none()
}

fn transport_error(error: &(dyn Error + 'static)) -> ClientError {
    let mut current = Some(error);
    while let Some(error) = current {
        if error
            .downcast_ref::<hyper::Error>()
            .is_some_and(|source| source.is_closed() || source.is_incomplete_message())
        {
            return ClientError::TemporaryTransport;
        }
        // TLS certificate errors surface as invalid data and are deliberately excluded.
        if error.downcast_ref::<io::Error>().is_some_and(|source| {
            matches!(
                source.kind(),
                io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::TimedOut
            )
        }) {
            return ClientError::TemporaryTransport;
        }
        current = error.source();
    }
    ClientError::Transport
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use hickory_resolver::config::{NameServerConfig, ResolveHosts, ResolverConfig, ResolverOpts};
    use tokio::{net::UdpSocket, time::timeout};

    use super::*;

    #[tokio::test]
    async fn test_should_release_pending_dns_sockets_on_timeout() -> anyhow::Result<()> {
        let server = UdpSocket::bind("127.0.0.1:0").await?;
        let address = server.local_addr()?;
        let mut nameserver = NameServerConfig::udp(address.ip());
        nameserver
            .connections
            .first_mut()
            .ok_or_else(|| anyhow::anyhow!("missing UDP configuration"))?
            .port = address.port();
        let mut options = ResolverOpts::default();
        options.use_hosts_file = ResolveHosts::Never;
        options.timeout = Duration::from_secs(5);
        let dns = Dns::new(ResolverConfig::from_name_servers(vec![nameserver]), options);

        let mut endpoint = Endpoint::new(Upstream::new(
            "dns",
            "https://example.test",
            UpstreamSettings::default(),
        )?)?;
        endpoint.resolver = dns;
        let mut lookup = Box::pin(endpoint.address(1));
        let mut buffer = [0; 512];
        let mut sockets = Vec::new();
        for _ in 0..2 {
            let peer = tokio::select! {
                result = &mut lookup => anyhow::bail!("DNS returned before cancellation: {result:?}"),
                result = timeout(Duration::from_secs(2), server.recv_from(&mut buffer)) => result??.1,
            };
            sockets.push(peer);
        }
        assert!(timeout(Duration::from_millis(20), lookup).await.is_err());
        for peer in sockets {
            UdpSocket::bind(peer).await?;
        }
        assert!(
            timeout(Duration::from_millis(50), server.recv_from(&mut buffer))
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_should_close_dns_tcp_fallback_after_timeout() -> anyhow::Result<()> {
        use hickory_resolver::proto::op::{Message, MessageType};
        use tokio::{io::AsyncReadExt, net::TcpListener, sync::oneshot};

        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let address = tcp.local_addr()?;
        let udp = UdpSocket::bind(address).await?;
        let mut nameserver = NameServerConfig::udp_and_tcp(address.ip());
        for connection in &mut nameserver.connections {
            connection.port = address.port();
        }
        let mut options = ResolverOpts::default();
        options.use_hosts_file = ResolveHosts::Never;
        options.timeout = Duration::from_secs(5);
        let dns = Dns::new(ResolverConfig::from_name_servers(vec![nameserver]), options);
        let mut endpoint = Endpoint::new(Upstream::new(
            "dns",
            "https://example.test",
            UpstreamSettings::default(),
        )?)?;
        endpoint.resolver = dns;
        let (tcp_ready, cancel) = oneshot::channel();
        let server = async {
            let mut packet = [0; 512];
            let (len, peer) = udp.recv_from(&mut packet).await?;
            let bytes = packet
                .get(..len)
                .ok_or_else(|| anyhow::anyhow!("invalid received DNS datagram length"))?;
            let mut response = Message::from_vec(bytes)?;
            response.metadata.message_type = MessageType::Response;
            response.metadata.truncation = true;
            udp.send_to(&response.to_vec()?, peer).await?;
            let (mut socket, _) = tcp.accept().await?;
            let size = socket.read_u16().await?;
            let mut query = vec![0; usize::from(size)];
            socket.read_exact(&mut query).await?;
            assert_eq!(Message::from_vec(&query)?.queries, response.queries);
            tcp_ready
                .send(())
                .map_err(|()| anyhow::anyhow!("lookup canceled before TCP fallback"))?;
            let mut trailing = [0; 1];
            assert_eq!(socket.read(&mut trailing).await?, 0);
            Ok::<_, anyhow::Error>(())
        };
        let client = async {
            let mut lookup = Box::pin(endpoint.address(1));
            tokio::select! {
                result = &mut lookup => anyhow::bail!("DNS completed before test cancellation: {result:?}"),
                signal = cancel => signal?,
            }
            assert!(timeout(Duration::from_millis(30), lookup).await.is_err());
            Ok::<_, anyhow::Error>(())
        };
        let (server, client) = timeout(Duration::from_secs(2), async {
            tokio::join!(server, client)
        })
        .await?;
        server?;
        client
    }
}
