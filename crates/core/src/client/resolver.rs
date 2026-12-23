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

/// Where a connect goes, from one parse of its URL.
#[derive(Debug)]
pub(super) struct ConnectTarget {
    /// The URL as given.
    pub(super) url: url::Url,
    /// The URL wtransport connects to: `url` with the serverName as host.
    pub(super) connect_url: String,
    /// Keeps the dial on the URL host when the connect URL names the SNI.
    pub(super) resolver: Option<StaticSocketResolver>,
    /// The destination IP when the URL host is one; `None` for a name
    /// wtransport or the resolver looks up.
    pub(super) destination_ip: Option<std::net::IpAddr>,
}

/// Build the connect target. When serverName is provided, the connect URL
/// carries it for TLS SNI and the resolver keeps the dial on the original URL
/// host (an IP, or a name resolved by the OS).
pub(super) fn connect_url_and_resolver(
    url: &str,
    server_name: Option<&str>,
) -> std::result::Result<ConnectTarget, String> {
    let parsed =
        url::Url::parse(url).map_err(|e| format!("E_INVALID_ARGUMENT: invalid URL: {}", e))?;
    if parsed.scheme() != "https" {
        return Err(format!(
            "E_UNSUPPORTED_ARGUMENT: connect only supports https URLs, got {}:",
            parsed.scheme()
        ));
    }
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

    // The resolver is `Fixed` exactly when the URL host is an IP, and then
    // dials that IP, so the URL host names the destination in every form.
    let destination_ip = url_host_ip(&parsed);
    Ok(ConnectTarget {
        url: parsed,
        connect_url,
        resolver,
        destination_ip,
    })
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
