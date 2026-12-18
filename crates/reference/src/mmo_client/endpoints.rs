use super::*;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use wtransport::{ClientConfig, Endpoint};

/* -------------------------------------------------------------------------- */
/* Endpoints                                                                   */
/* -------------------------------------------------------------------------- */

pub(super) type ClientEndpoint = Endpoint<wtransport::endpoint::endpoint_side::Client>;

pub(super) struct EndpointPool {
    pub(super) endpoints: Vec<Arc<ClientEndpoint>>,
    pub(super) distinct_source_ips: usize,
    pub(super) source_addresses: Vec<SocketAddr>,
}

const LOOPBACK_DISTINCT_IP_ENDPOINT_CAP: usize = 250;

const ENDPOINT_FD_RESERVE: u64 = 64;

/// An endpoint layout `validate_endpoint_configuration` accepted: the only
/// input `build_endpoints` takes, so the pool is never built from unchecked
/// options. Nothing in this binary changes `RLIMIT_NOFILE` after the check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EndpointConfig {
    count: usize,
    bind_default: bool,
    fixed_source_port_base: Option<u16>,
}

impl EndpointConfig {
    /// The default layout: one endpoint on loopback-distinct-IP binding.
    pub(super) const DEFAULT: Self = Self {
        count: 1,
        bind_default: false,
        fixed_source_port_base: None,
    };
}

pub(super) fn validate_endpoint_configuration(
    count: usize,
    bind_default: bool,
    fixed_source_port_base: Option<u16>,
    nofile_soft_limit: Option<u64>,
) -> Result<EndpointConfig, Box<dyn std::error::Error>> {
    if count == 0 {
        return Err("mmo-client: --endpoints must be a positive integer".into());
    }
    if !bind_default
        && fixed_source_port_base.is_none()
        && count > LOOPBACK_DISTINCT_IP_ENDPOINT_CAP
    {
        return Err(format!(
            "mmo-client: loopback-distinct-IP mode supports at most {LOOPBACK_DISTINCT_IP_ENDPOINT_CAP} endpoints"
        )
        .into());
    }
    if let Some(base) = fixed_source_port_base {
        if base == 0 || usize::from(base).saturating_add(count - 1) > usize::from(u16::MAX) {
            return Err(format!(
                "mmo-client: fixed source port range {base}..+{} exceeds 1..65535",
                count - 1
            )
            .into());
        }
    }
    if let Some(limit) = nofile_soft_limit {
        let required = u64::try_from(count)
            .unwrap_or(u64::MAX)
            .saturating_add(ENDPOINT_FD_RESERVE);
        if required > limit {
            return Err(format!(
                "mmo-client: endpoint file-descriptor preflight requires {required} descriptors but soft limit is {limit}"
            )
            .into());
        }
    }
    Ok(EndpointConfig {
        count,
        bind_default,
        fixed_source_port_base,
    })
}

pub(super) fn fixed_source_address(
    base: u16,
    index: usize,
) -> Result<SocketAddr, Box<dyn std::error::Error>> {
    let port = usize::from(base)
        .checked_add(index)
        .filter(|port| *port <= usize::from(u16::MAX))
        .ok_or_else(|| "mmo-client: fixed source port range overflow".to_string())?;
    Ok(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        port as u16,
    ))
}

pub(super) fn connect_start_offset(index: usize, rate_per_sec: u64) -> Duration {
    if rate_per_sec == 0 {
        return Duration::ZERO;
    }
    let nanos = (index as u128)
        .saturating_mul(1_000_000_000u128)
        .checked_div(u128::from(rate_per_sec))
        .unwrap_or(0)
        .min(u128::from(u64::MAX));
    Duration::from_nanos(nanos as u64)
}

pub(super) fn achieved_connect_start_rate(offsets_ns: &[u64]) -> Option<f64> {
    let first = *offsets_ns.first()?;
    let last = *offsets_ns.last()?;
    if offsets_ns.len() < 2 || last <= first {
        return None;
    }
    Some((offsets_ns.len() - 1) as f64 * 1_000_000_000.0 / (last - first) as f64)
}

#[derive(Debug, PartialEq)]
pub(super) struct ConnectStartProof {
    pub(super) offered: usize,
    pub(super) achieved: usize,
    pub(super) achieved_rate_per_sec: Option<f64>,
}

impl ConnectStartProof {
    pub(super) fn from_offsets(offered: usize, offsets_ns: &mut [u64]) -> Self {
        offsets_ns.sort_unstable();
        Self {
            offered,
            achieved: offsets_ns.len(),
            achieved_rate_per_sec: achieved_connect_start_rate(offsets_ns),
        }
    }

    pub(super) fn to_json(&self) -> String {
        format!(
            "{{\"offered\":{},\"achieved\":{},\"achievedRatePerSec\":{}}}",
            self.offered,
            self.achieved,
            json_num(self.achieved_rate_per_sec),
        )
    }
}

pub(super) fn endpoint_source_addresses_json(addresses: &[SocketAddr]) -> String {
    addresses
        .iter()
        .map(|address| format!("\"{}\"", escape(&address.to_string())))
        .collect::<Vec<_>>()
        .join(",")
}

pub(super) fn endpoint_index(session_index: usize, endpoint_count: usize) -> usize {
    session_index % endpoint_count.max(1)
}

/// Install the sharded arms' opening-DCID provider on one endpoint's config.
/// Without it the endpoint keeps quinn's default provider.
fn with_dcid_provider(
    mut config: ClientConfig,
    provider: &Option<g6_sharding::DcidProvider>,
) -> ClientConfig {
    if let Some(provider) = provider {
        config
            .quic_config_mut()
            .initial_dst_cid_provider(Arc::clone(provider));
    }
    config
}

pub(super) fn build_endpoints(
    config: &EndpointConfig,
    dcid_provider: Option<g6_sharding::DcidProvider>,
) -> Result<EndpointPool, Box<dyn std::error::Error>> {
    let EndpointConfig {
        count,
        bind_default,
        fixed_source_port_base,
    } = *config;
    let mut endpoints = Vec::with_capacity(count);
    let mut source_addresses = Vec::with_capacity(count);
    let mut distinct_source_ips = 0usize;
    for k in 0..count {
        let mut endpoint = None;
        if let Some(base) = fixed_source_port_base {
            let addr = fixed_source_address(base, k)?;
            let config = ClientConfig::builder()
                .with_bind_address(addr)
                .with_no_cert_validation()
                .keep_alive_interval(Some(KEEP_ALIVE))
                .max_idle_timeout(Some(MAX_IDLE))?
                .build();
            endpoint = Some(
                Endpoint::client(with_dcid_provider(config, &dcid_provider)).map_err(|error| {
                    format!("mmo-client: fixed source bind {addr} failed: {error}")
                })?,
            );
        } else if count > 1 && !bind_default {
            let octet = u8::try_from(1 + (k % 250)).unwrap_or(1);
            let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, octet, 1)), 0);
            let config = ClientConfig::builder()
                .with_bind_address(addr)
                .with_no_cert_validation()
                .keep_alive_interval(Some(KEEP_ALIVE))
                .max_idle_timeout(Some(MAX_IDLE))?
                .build();
            match Endpoint::client(with_dcid_provider(config, &dcid_provider)) {
                Ok(e) => {
                    distinct_source_ips += 1;
                    endpoint = Some(e);
                }
                Err(e) => eprintln!("mmo-client: bind {addr} failed ({e}); using default bind"),
            }
        }
        let endpoint = match endpoint {
            Some(e) => e,
            None => {
                let config = ClientConfig::builder()
                    .with_bind_default()
                    .with_no_cert_validation()
                    .keep_alive_interval(Some(KEEP_ALIVE))
                    .max_idle_timeout(Some(MAX_IDLE))?
                    .build();
                Endpoint::client(with_dcid_provider(config, &dcid_provider))?
            }
        };
        source_addresses.push(endpoint.local_addr()?);
        endpoints.push(Arc::new(endpoint));
    }
    Ok(EndpointPool {
        endpoints,
        distinct_source_ips,
        source_addresses,
    })
}
