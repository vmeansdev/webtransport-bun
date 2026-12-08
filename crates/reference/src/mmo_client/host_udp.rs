use std::fs;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct HostUdpCounters {
    pub(super) in_datagrams: u64,
    pub(super) no_ports: u64,
    pub(super) in_errors: u64,
    pub(super) out_datagrams: u64,
    pub(super) rcvbuf_errors: u64,
    pub(super) sndbuf_errors: u64,
}

impl HostUdpCounters {
    pub(super) fn to_json(self) -> String {
        format!(
            concat!(
                "{{\"InDatagrams\":{},\"NoPorts\":{},\"InErrors\":{},",
                "\"OutDatagrams\":{},\"RcvbufErrors\":{},\"SndbufErrors\":{}}}"
            ),
            self.in_datagrams,
            self.no_ports,
            self.in_errors,
            self.out_datagrams,
            self.rcvbuf_errors,
            self.sndbuf_errors,
        )
    }
}

#[derive(Default)]
pub(super) struct HostUdpSamples {
    pub(super) connect: Option<HostUdpCounters>,
    pub(super) steady: Option<HostUdpCounters>,
    pub(super) drain: Option<HostUdpCounters>,
    pub(super) idle: Option<HostUdpCounters>,
}

impl HostUdpSamples {
    pub(super) fn to_json(&self) -> String {
        format!(
            "{{\"connect\":{},\"steady\":{},\"drain\":{},\"idle\":{}}}",
            self.connect
                .map(HostUdpCounters::to_json)
                .unwrap_or_else(|| "null".to_string()),
            self.steady
                .map(HostUdpCounters::to_json)
                .unwrap_or_else(|| "null".to_string()),
            self.drain
                .map(HostUdpCounters::to_json)
                .unwrap_or_else(|| "null".to_string()),
            self.idle
                .map(HostUdpCounters::to_json)
                .unwrap_or_else(|| "null".to_string()),
        )
    }
}

const HOST_UDP_COUNTER_FIELDS: [&str; 6] = [
    "InDatagrams",
    "NoPorts",
    "InErrors",
    "OutDatagrams",
    "RcvbufErrors",
    "SndbufErrors",
];

fn parse_host_udp_counter(keys: &[&str], values: &[&str], field: &str) -> Option<u64> {
    let index = keys.iter().position(|key| *key == field)?;
    if keys.iter().filter(|key| **key == field).count() != 1 {
        return None;
    }
    let raw = *values.get(index)?;
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

pub(super) fn parse_host_udp_counters(text: &str) -> Option<HostUdpCounters> {
    let mut udp_lines = text
        .lines()
        .filter(|line| line.trim_start().starts_with("Udp:"));
    let header = udp_lines.next()?;
    let values = udp_lines.next()?;
    let keys = header.split_whitespace().skip(1).collect::<Vec<_>>();
    let values = values.split_whitespace().skip(1).collect::<Vec<_>>();
    for field in HOST_UDP_COUNTER_FIELDS {
        if keys.iter().filter(|key| **key == field).count() != 1 {
            return None;
        }
    }
    Some(HostUdpCounters {
        in_datagrams: parse_host_udp_counter(&keys, &values, "InDatagrams")?,
        no_ports: parse_host_udp_counter(&keys, &values, "NoPorts")?,
        in_errors: parse_host_udp_counter(&keys, &values, "InErrors")?,
        out_datagrams: parse_host_udp_counter(&keys, &values, "OutDatagrams")?,
        rcvbuf_errors: parse_host_udp_counter(&keys, &values, "RcvbufErrors")?,
        sndbuf_errors: parse_host_udp_counter(&keys, &values, "SndbufErrors")?,
    })
}

pub(super) fn sample_host_udp() -> Option<HostUdpCounters> {
    fs::read_to_string("/proc/net/snmp")
        .ok()
        .and_then(|text| parse_host_udp_counters(&text))
}

pub(super) fn host_udp_json(enabled: bool, samples: &HostUdpSamples) -> Option<String> {
    enabled.then(|| samples.to_json())
}
