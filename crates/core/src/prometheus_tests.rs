use super::{js_number, prometheus_text};
use crate::metrics::{HistogramSnapshot, ServerMetricsSnapshot};

const PREFIX: &str = "webtransport_";

fn labels(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).into(), (*value).into()))
        .collect()
}

fn samples(metrics: &ServerMetricsSnapshot, pairs: &[(&str, &str)], series: &str) -> Vec<String> {
    prometheus_text(metrics, PREFIX, &labels(pairs))
        .lines()
        .filter(|line| line.starts_with(&format!("{PREFIX}{series}")))
        .map(String::from)
        .collect()
}

#[test]
fn label_names_are_sanitised_and_keep_their_order() {
    let given = [
        ("camelCase", "a"),
        ("server-id", "b"),
        ("9x", "c"),
        ("", "d"),
        ("é😀", "e"),
    ];
    assert_eq!(
        samples(&ServerMetricsSnapshot::default(), &given, "sessions_active"),
        [r#"webtransport_sessions_active{camelCase="a",server_id="b",_9x="c",_="d",___="e"} 0"#]
    );
}

#[test]
fn label_values_escape_backslash_newline_and_quote() {
    assert_eq!(
        samples(
            &ServerMetricsSnapshot::default(),
            &[("node", "a\\b\nc\"d é")],
            "sessions_active"
        ),
        ["webtransport_sessions_active{node=\"a\\\\b\\nc\\\"d é\"} 0"]
    );
}

#[test]
fn every_counter_and_gauge_reports_its_own_field() {
    let metrics = ServerMetricsSnapshot {
        sessions_active: 1,
        handshakes_in_flight: 2,
        streams_active: 3,
        session_tasks_active: 4,
        stream_tasks_active: 5,
        queued_bytes_global: 6,
        datagrams_in: 7,
        datagrams_out: 8,
        datagrams_dropped: 9,
        backpressure_wait_count: 10,
        backpressure_timeout_count: 11,
        stream_write_wait_count: 12,
        stream_write_timeout_count: 13,
        rate_limited_count: 14,
        limit_exceeded_count: 15,
        sni_cert_selections: 16,
        default_cert_selections: 17,
        unknown_sni_rejected_count: 18,
        datagrams_dropped_transport_buffer: 19,
        streams_abandoned: 20,
        ..Default::default()
    };
    let text = prometheus_text(&metrics, "p_", &[]);
    let families: Vec<_> = text
        .split("# HELP ")
        .skip(1)
        .take(20)
        .map(|family| {
            let mut lines = family.lines().skip(1);
            (
                lines.next().unwrap_or_default(),
                lines.next().unwrap_or_default(),
            )
        })
        .collect();
    let expected = [
        ("sessions_active", "gauge"),
        ("handshakes_in_flight", "gauge"),
        ("streams_active", "gauge"),
        ("session_tasks_active", "gauge"),
        ("stream_tasks_active", "gauge"),
        ("queued_bytes_global", "gauge"),
        ("datagrams_in", "counter"),
        ("datagrams_out", "counter"),
        ("datagrams_dropped", "counter"),
        ("backpressure_wait_total", "counter"),
        ("backpressure_timeout_total", "counter"),
        ("stream_write_wait_total", "counter"),
        ("stream_write_timeout_total", "counter"),
        ("rate_limited_total", "counter"),
        ("limit_exceeded_total", "counter"),
        ("tls_sni_cert_selections_total", "counter"),
        ("tls_default_cert_selections_total", "counter"),
        ("tls_unknown_sni_rejected_total", "counter"),
        ("datagrams_dropped_transport_buffer", "counter"),
        ("streams_abandoned_total", "counter"),
    ];
    assert_eq!(families.len(), expected.len());
    for (index, ((kind_line, sample), (name, kind))) in families.iter().zip(expected).enumerate() {
        assert_eq!(*kind_line, format!("# TYPE p_{name} {kind}"));
        assert_eq!(*sample, format!("p_{name} {}", index + 1));
    }
    assert!(text.starts_with("# HELP p_sessions_active Current open sessions\n"));
    assert!(text.ends_with("p_stream_open_latency_seconds_sum 0\n"));
}

#[test]
fn histograms_keep_cumulative_counts_and_label_every_sample() {
    let metrics = ServerMetricsSnapshot {
        handshake_latency: HistogramSnapshot {
            le: vec![0.000001, 0.5, 1.0, f64::INFINITY],
            cumulative_count: vec![1, 3, 3],
            count: 4,
            sum_secs: 0.021,
        },
        ..Default::default()
    };
    assert_eq!(
        samples(&metrics, &[("node-id", "a\"b")], "handshake_latency"),
        [
            r#"webtransport_handshake_latency_seconds_bucket{le="0.000001",node_id="a\"b"} 1"#,
            r#"webtransport_handshake_latency_seconds_bucket{le="0.5",node_id="a\"b"} 3"#,
            r#"webtransport_handshake_latency_seconds_bucket{le="1",node_id="a\"b"} 3"#,
            r#"webtransport_handshake_latency_seconds_bucket{le="+Inf",node_id="a\"b"} 0"#,
            r#"webtransport_handshake_latency_seconds_bucket{le="+Inf",node_id="a\"b"} 4"#,
            r#"webtransport_handshake_latency_seconds_count{node_id="a\"b"} 4"#,
            r#"webtransport_handshake_latency_seconds_sum{node_id="a\"b"} 0.021"#,
        ]
    );
    assert_eq!(
        samples(
            &ServerMetricsSnapshot::default(),
            &[],
            "stream_open_latency"
        ),
        [
            r#"webtransport_stream_open_latency_seconds_bucket{le="+Inf"} 0"#,
            "webtransport_stream_open_latency_seconds_count 0",
            "webtransport_stream_open_latency_seconds_sum 0",
        ]
    );
}

/// Expected strings are what `String(value)` returns in JavaScript.
#[test]
fn numbers_print_as_javascript_prints_them() {
    let cases = [
        (0.0, "0"),
        (-0.0, "0"),
        (1.0, "1"),
        (-2.5, "-2.5"),
        (0.1 + 0.2, "0.30000000000000004"),
        (123.456, "123.456"),
        (1e-6, "0.000001"),
        (1.5e-6, "0.0000015"),
        (1e-7, "1e-7"),
        (1.25e-7, "1.25e-7"),
        (9_007_199_254_740_991.0, "9007199254740991"),
        (u64::MAX as f64, "18446744073709552000"),
        // Halfway between two shortest forms: JavaScript takes the even digit.
        (1_477_436_763_610_392.0 + 0.25, "1477436763610392.2"),
        (1_477_436_763_610_392.0 + 0.75, "1477436763610392.8"),
        (1e20, "100000000000000000000"),
        (1e21, "1e+21"),
        (1.5e300, "1.5e+300"),
        (5e-324, "5e-324"),
        (f64::MAX, "1.7976931348623157e+308"),
        (f64::NAN, "NaN"),
        (f64::INFINITY, "Infinity"),
        (f64::NEG_INFINITY, "-Infinity"),
    ];
    for (value, text) in cases {
        assert_eq!(js_number(value), text);
    }
}
