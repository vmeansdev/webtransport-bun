//! Prometheus text for a server snapshot. The TypeScript `metricsToPrometheus`
//! prints the same bytes: `prometheus-parity.test.ts` compares the two.

use crate::metrics::{HistogramSnapshot, ServerMetricsSnapshot};

/// The snapshot in the exposition format, version 0.0.4. `prefix` starts every
/// series name (`webtransport_` by default in the bindings) and `labels` go on
/// every sample in the given order. A character a label name may not hold
/// becomes `_`.
pub fn prometheus_text(
    metrics: &ServerMetricsSnapshot,
    prefix: &str,
    labels: &[(String, String)],
) -> String {
    let mut text = Exposition::new(prefix, labels);
    for (name, kind, help, value) in scalars(metrics) {
        text.family(name, kind, help);
        text.sample(name, value);
    }
    text.histogram("handshake_latency", &metrics.handshake_latency);
    text.histogram(
        "datagram_enqueue_latency",
        &metrics.datagram_enqueue_latency,
    );
    text.histogram("stream_open_latency", &metrics.stream_open_latency);
    text.out
}

type Scalar = (&'static str, &'static str, &'static str, f64);

#[rustfmt::skip]
fn scalars(m: &ServerMetricsSnapshot) -> [Scalar; 20] {
    const GAUGE: &str = "gauge";
    const COUNTER: &str = "counter";
    [
        ("sessions_active", GAUGE, "Current open sessions", m.sessions_active.into()),
        ("handshakes_in_flight", GAUGE, "Handshakes in progress", m.handshakes_in_flight.into()),
        ("streams_active", GAUGE, "Active streams", m.streams_active.into()),
        ("session_tasks_active", GAUGE, "Internal session tasks", m.session_tasks_active.into()),
        ("stream_tasks_active", GAUGE, "Internal stream tasks", m.stream_tasks_active.into()),
        ("queued_bytes_global", GAUGE, "Queued receive bytes plus queued stream-send bytes", m.queued_bytes_global as f64),
        ("datagrams_in", COUNTER, "Datagrams received", m.datagrams_in as f64),
        ("datagrams_out", COUNTER, "Datagrams sent", m.datagrams_out as f64),
        ("datagrams_dropped", COUNTER, "Datagrams dropped", m.datagrams_dropped as f64),
        ("backpressure_wait_total", COUNTER, "Datagram sends that waited for byte budget", m.backpressure_wait_count as f64),
        ("backpressure_timeout_total", COUNTER, "Datagram sends that timed out waiting for byte budget", m.backpressure_timeout_count as f64),
        ("stream_write_wait_total", COUNTER, "Stream writes that had to wait to be taken, once per write", m.stream_write_wait_count as f64),
        ("stream_write_timeout_total", COUNTER, "Stream writes that failed with E_BACKPRESSURE_TIMEOUT", m.stream_write_timeout_count as f64),
        ("rate_limited_total", COUNTER, "Handshakes, stream opens and datagrams refused by a rate limit", m.rate_limited_count as f64),
        ("limit_exceeded_total", COUNTER, "Sessions rejected (limits)", m.limit_exceeded_count as f64),
        ("tls_sni_cert_selections_total", COUNTER, "Handshakes served by hostname-specific SNI certs", m.sni_cert_selections as f64),
        ("tls_default_cert_selections_total", COUNTER, "Handshakes served by the default certificate", m.default_cert_selections as f64),
        ("tls_unknown_sni_rejected_total", COUNTER, "Handshakes rejected because SNI did not match a configured hostname", m.unknown_sni_rejected_count as f64),
        ("datagrams_dropped_transport_buffer", COUNTER, "Datagrams the transport evicted from a full receive buffer (also in datagrams_dropped)", m.datagrams_dropped_transport_buffer as f64),
        ("streams_abandoned_total", COUNTER, "Streams released by garbage collection (application stream leak)", m.streams_abandoned as f64),
    ]
}

struct Exposition<'a> {
    out: String,
    prefix: &'a str,
    labels: String,
}

impl<'a> Exposition<'a> {
    fn new(prefix: &'a str, labels: &[(String, String)]) -> Self {
        let labels: Vec<_> = labels
            .iter()
            .map(|(name, value)| format!("{}=\"{}\"", label_name(name), label_value(value)))
            .collect();
        Self {
            out: String::new(),
            prefix,
            labels: labels.join(","),
        }
    }

    fn family(&mut self, name: &str, kind: &str, help: &str) {
        let prefix = self.prefix;
        self.out.push_str(&format!(
            "# HELP {prefix}{name} {help}\n# TYPE {prefix}{name} {kind}\n"
        ));
    }

    fn sample(&mut self, name: &str, value: f64) {
        let labels = match self.labels.as_str() {
            "" => String::new(),
            labels => format!("{{{labels}}}"),
        };
        self.line(name, &labels, value);
    }

    fn bucket(&mut self, name: &str, le: &str, count: u64) {
        let labels = match self.labels.as_str() {
            "" => format!("{{le=\"{le}\"}}"),
            labels => format!("{{le=\"{le}\",{labels}}}"),
        };
        self.line(name, &labels, count as f64);
    }

    fn line(&mut self, name: &str, labels: &str, value: f64) {
        let (prefix, value) = (self.prefix, js_number(value));
        self.out
            .push_str(&format!("{prefix}{name}{labels} {value}\n"));
    }

    fn histogram(&mut self, name: &str, histogram: &HistogramSnapshot) {
        let name = format!("{name}_seconds");
        self.family(&name, "histogram", "Latency histogram (seconds)");
        let bucket = format!("{name}_bucket");
        let counts = histogram.cumulative_count.iter().copied();
        for (le, count) in histogram.le.iter().zip(counts.chain(std::iter::repeat(0))) {
            let le = if *le >= 1e308 {
                "+Inf".into()
            } else {
                js_number(*le)
            };
            self.bucket(&bucket, &le, count);
        }
        self.bucket(&bucket, "+Inf", histogram.count);
        self.sample(&format!("{name}_count"), histogram.count as f64);
        self.sample(&format!("{name}_sum"), histogram.sum_secs);
    }
}

fn label_name(name: &str) -> String {
    let mut safe = String::with_capacity(name.len() + 1);
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        safe.push('_');
    }
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            safe.push(c);
        } else {
            // JavaScript replaces each UTF-16 unit, so an emoji gives two.
            safe.extend(std::iter::repeat_n('_', c.len_utf16()));
        }
    }
    safe
}

fn label_value(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('"', "\\\"")
}

/// `String(value)` in JavaScript, where Rust never uses an exponent and prints
/// every digit of a large integer.
fn js_number(value: f64) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value == 0.0 {
        return "0".into();
    }
    let sign = if value < 0.0 { "-" } else { "" };
    if value.is_infinite() {
        return format!("{sign}Infinity");
    }
    let scientific = shortest_scientific(value.abs());
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if (-6..21).contains(&exponent) {
        let digits = mantissa.replace('.', "");
        let point = exponent + 1;
        return if point <= 0 {
            let zeros = "0".repeat(point.unsigned_abs() as usize);
            format!("{sign}0.{zeros}{digits}")
        } else if digits.len() <= point as usize {
            format!("{sign}{digits:0<width$}", width = point as usize)
        } else {
            let (whole, fraction) = digits.split_at(point as usize);
            format!("{sign}{whole}.{fraction}")
        };
    }
    let plus = if exponent > 0 { "+" } else { "" };
    format!("{sign}{mantissa}e{plus}{exponent}")
}

/// The shortest digits that read back as `value`. When two such forms are
/// equally close, JavaScript takes the even one and `{:e}` may take the odd.
fn shortest_scientific(value: f64) -> String {
    let shortest = format!("{value:e}");
    let mantissa = shortest.split('e').next().unwrap_or_default();
    let decimals = mantissa.len().saturating_sub(2);
    let even = format!("{value:.decimals$e}");
    if even.parse() == Ok(value) {
        even
    } else {
        shortest
    }
}

#[cfg(test)]
#[path = "prometheus_tests.rs"]
mod tests;
