//! Client DNS resolution, bind-family selection, and admitted stream accept helper.

use super::ClientMetrics;
use std::net::SocketAddr;
use std::sync::Arc;

pub(super) const DEFAULT_HANDSHAKE_TIMEOUT_MS: u64 = 10_000;

/// Accepts the next peer stream that fits under the session cap, handing the
/// ones over it to `refuse`, the way the server's accept loop does. Returns
/// the stream with the guard that releases its slot.
pub(super) async fn accept_admitted<T, E, F, Fut>(
    mut accept: F,
    refuse: impl Fn(T),
    metrics: &Arc<ClientMetrics>,
    kind: crate::client_stream::StreamKind,
    cap: u64,
) -> std::result::Result<(T, crate::client_stream::StreamGuard), E>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<T, E>>,
{
    loop {
        let stream = accept().await?;
        if metrics.try_admit_stream(kind, cap) {
            let guard = crate::client_stream::StreamGuard::client(Arc::clone(metrics), kind);
            return Ok((stream, guard));
        }
        refuse(stream);
    }
}

/// Resolver used when `serverName` overrides the URL host: the connect URL then
/// carries the SNI name, and this resolver keeps the dial aimed at the URL's own
/// host. Without it wtransport would resolve the SNI name, which usually does not
/// exist in DNS (`serverName: "wt.test"` against `https://localhost:4433`).
#[derive(Clone, Debug)]
pub(super) enum StaticSocketResolver {
    /// The URL host was an IP literal.
    Fixed(std::net::SocketAddr),
    /// The URL host was a name, resolved like wtransport's default resolver
    /// would (first address from the OS).
    Host(String),
}

impl StaticSocketResolver {
    fn fixed_ip(&self) -> Option<std::net::IpAddr> {
        match self {
            Self::Fixed(addr) => Some(addr.ip()),
            Self::Host(_) => None,
        }
    }
}

impl wtransport::config::DnsResolver for StaticSocketResolver {
    fn resolve(&self, _host: &str) -> std::pin::Pin<Box<dyn wtransport::config::DnsLookupFuture>> {
        let this = self.clone();
        Box::pin(async move {
            match this {
                Self::Fixed(addr) => Ok(Some(addr)),
                Self::Host(host_port) => Ok(tokio::net::lookup_host(host_port).await?.next()),
            }
        })
    }
}

/// The URL host as an IP, brackets already stripped by the parser (`host_str()`
/// keeps them for IPv6, so parsing it as an `IpAddr` fails on `[::1]`).
pub(super) fn url_host_ip(url: &url::Url) -> Option<std::net::IpAddr> {
    match url.host()? {
        url::Host::Ipv4(ip) => Some(ip.into()),
        url::Host::Ipv6(ip) => Some(ip.into()),
        url::Host::Domain(_) => None,
    }
}

/// Build (connect_url, optional custom resolver). When serverName is provided, the
/// connect URL carries it for TLS SNI and the resolver keeps the dial on the
/// original URL host (an IP, or a name resolved by the OS).
pub(super) fn connect_url_and_resolver(
    url: &str,
    server_name: Option<&str>,
) -> std::result::Result<(String, Option<StaticSocketResolver>), String> {
    let parsed =
        url::Url::parse(url).map_err(|e| format!("E_INVALID_ARGUMENT: invalid URL: {}", e))?;
    let port = parsed.port().unwrap_or(443);

    let (connect_url, resolver) = match (parsed.host_str(), server_name) {
        (Some(host), Some(sni)) if !sni.is_empty() => {
            let resolver = match url_host_ip(&parsed) {
                Some(ip) => StaticSocketResolver::Fixed(SocketAddr::new(ip, port)),
                None => StaticSocketResolver::Host(format!("{host}:{port}")),
            };
            let mut p = parsed.clone();
            let invalid = || format!("E_INVALID_ARGUMENT: invalid serverName for SNI: {}", sni);
            // serverName is the SNI only, so it must parse whole as a domain
            // (an IP literal, in any spelling the URL parser normalises to
            // one, would be dialed by wtransport without the resolver, and a
            // port would be dropped or dialed) that rustls takes (a label over
            // 63 octets or a name over 253 would fail later as E_INTERNAL).
            let name = match url::Host::parse(sni) {
                Ok(url::Host::Domain(name)) => name,
                _ => return Err(invalid()),
            };
            if !matches!(
                rustls::pki_types::ServerName::try_from(name.as_str()),
                Ok(rustls::pki_types::ServerName::DnsName(_))
            ) {
                return Err(invalid());
            }
            p.set_host(Some(&name)).map_err(|_| invalid())?;
            (p.to_string(), Some(resolver))
        }
        _ => (url.to_string(), None),
    };

    Ok((connect_url, resolver))
}

/// The address family a client endpoint binds in.
///
/// `with_bind_default()` is `IpBindConfig::InAddrAnyDual` -- `bind("::", 0)` with
/// `IPV6_V6ONLY` cleared. On macOS the ephemeral-port allocator for that bind consults
/// only the IPv6 PCB table, so it will hand back a port an IPv4 socket already owns
/// (measured 2026-09-06 on this host: 1 collision in 40,000 dual-stack draws against a
/// held `127.0.0.1:P`; 0 in 40,000 `0.0.0.0:0` draws and 0 in 40,000 `127.0.0.1:0`
/// draws). Every datagram the peer then addresses to `127.0.0.1:<that port>` is
/// delivered to the more specific socket, so the client's Initial reaches the server,
/// the server answers, the answer is swallowed, and the connect can only end at
/// `handshakeTimeoutMs`. Binding in the destination's family puts the draw in the same
/// table as the socket it must not collide with. A destination we cannot name here (a
/// hostname wtransport resolves itself) keeps the dual-stack bind.
pub(super) fn client_bind_config(
    destination: Option<std::net::IpAddr>,
) -> wtransport::config::IpBindConfig {
    match destination {
        Some(std::net::IpAddr::V4(_)) => wtransport::config::IpBindConfig::InAddrAnyV4,
        _ => wtransport::config::IpBindConfig::InAddrAnyDual,
    }
}

/// The destination IP a connect will actually send to, when this addon can name it.
///
/// `Some` exactly when the caller gave an IP host (the `StaticSocketResolver` branch of
/// `connect_url_and_resolver`, or a URL whose host parses as an IP); `None` when the host
/// is a name wtransport resolves itself.
pub(super) fn connect_destination_ip(
    connect_url: &str,
    custom_resolver: Option<&StaticSocketResolver>,
) -> Option<std::net::IpAddr> {
    match custom_resolver {
        Some(resolver) => resolver.fixed_ip(),
        None => url::Url::parse(connect_url)
            .ok()
            .as_ref()
            .and_then(url_host_ip),
    }
}
