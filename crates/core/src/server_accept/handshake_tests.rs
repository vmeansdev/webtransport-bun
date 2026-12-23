use super::{AcceptCtx, ErrorChain};
use crate::close_info::LogEvent;
use crate::runtime_events::{LogLevel, LogText, renders_text};
use crate::{limits, rate_limit, server_metrics};
use std::sync::Arc;
use tokio::sync::watch;

#[derive(Debug)]
struct Layer(&'static str, Option<Box<Layer>>);

impl std::fmt::Display for Layer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Layer {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.1.as_deref().map(|inner| inner as _)
    }
}

#[test]
fn an_error_chain_lists_every_source_outermost_first() {
    let error = Layer(
        "handshake",
        Some(Box::new(Layer(
            "tls",
            Some(Box::new(Layer("bad cert", None))),
        ))),
    );
    assert_eq!(
        ErrorChain(&error).to_string(),
        "handshake <- tls <- bad cert"
    );
    assert_eq!(ErrorChain(&Layer("alone", None)).to_string(), "alone");
}

const CELLS: [(&str, Option<LogText>); 3] = [
    ("none", None),
    ("redacted", Some(LogText::Redacted)),
    ("debug", Some(LogText::Verbatim)),
];
const LEVELS: [LogLevel; 4] = [
    LogLevel::Error,
    LogLevel::Warn,
    LogLevel::Info,
    LogLevel::Debug,
];

fn ctx(log_tx: Option<tokio::sync::mpsc::Sender<LogEvent>>, log_text: LogText) -> AcceptCtx {
    AcceptCtx {
        engine: std::sync::Arc::clone(crate::engine::for_tests()),
        owner_server_id: 0,
        metrics: Arc::new(server_metrics::ServerMetrics::default()),
        limits: limits::Limits::default(),
        rate_limits: rate_limit::RateLimits::default(),
        session_tx: None,
        request_tx: None,
        log_tx,
        log_text,
        early_data: crate::server_spawn::EarlyData::Off,
        shutdown: watch::channel(()).1,
    }
}

/// In a child whose stderr mode is fixed: for each listener cell, report the
/// authority gate, and per level the peer/text gate and whether the
/// listener got that level's marker.
fn report_cells() {
    for (cell, text) in CELLS {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let ctx = ctx(text.map(|_| tx), text.unwrap_or(LogText::Redacted));
        crate::process::report!("authority {cell} {}", ctx.shows_authority());
        for level in LEVELS {
            let marker = format!("m-{cell}-{}", level.as_str());
            ctx.log(
                level,
                format_args!("{marker}"),
                Some(([10, 0, 0, 1].into(), 9)),
            );
            let mut js = false;
            while let Ok(event) = rx.try_recv() {
                if event.msg == marker {
                    assert_eq!(event.peer_ip.as_deref(), Some("10.0.0.1"));
                    js = true;
                }
            }
            let gate = renders_text(&ctx.log_tx, ctx.log_text, level);
            crate::process::report!("gate {cell} {} {gate} {js}", level.as_str());
        }
    }
}

/// The peer address and the peer's `:authority` are built exactly where some
/// line shows them, over every listener and stderr configuration.
#[test]
fn log_fields_are_built_exactly_where_a_line_shows_them() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_some() {
        report_cells();
        return;
    }
    for stderr_on in [false, true] {
        let stderr = crate::test_support::diagnostic_child(stderr_on);
        for (cell, _) in CELLS {
            let mut shown_at = Vec::new();
            for level in LEVELS {
                let marker = format!("m-{cell}-{}", level.as_str());
                let line = format!("gate {cell} {} ", level.as_str());
                let gate_line = stderr
                    .lines()
                    .find_map(|l| l.strip_prefix(&line))
                    .unwrap_or_else(|| panic!("no {line}in {stderr}"));
                let (gate, js) = gate_line.split_once(' ').expect("gate and js");
                let on_stderr = stderr.lines().find(|l| l.contains(&marker));
                if let Some(l) = on_stderr {
                    assert!(l.ends_with(&format!("{marker} peer=10.0.0.1:9")), "{l}");
                }
                let shown = js == "true" || on_stderr.is_some();
                assert_eq!(
                    gate == "true",
                    shown,
                    "{cell} {} stderr={stderr_on}",
                    level.as_str()
                );
                if shown {
                    shown_at.push(level.as_str());
                }
            }
            let expected: &[&str] = match (cell, stderr_on) {
                ("debug", _) => &["error", "warn", "info", "debug"],
                (_, true) => &["error", "warn"],
                (_, false) => &[],
            };
            assert_eq!(shown_at, expected, "{cell} stderr={stderr_on}");
            let authority = format!("authority {cell} {}", stderr_on || cell == "debug");
            assert!(
                stderr.lines().any(|l| l == authority),
                "{authority} (stderr={stderr_on}):\n{stderr}"
            );
        }
    }
}
