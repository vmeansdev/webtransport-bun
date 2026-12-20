use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use wtransport::error::StreamWriteError;

pub(super) fn next_probe_id() -> u64 {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// `buf` refilled with `args`: one buffer serves every text datagram a
/// session sends, instead of a `String` per datagram.
pub(super) fn text_payload<'a>(buf: &'a mut String, args: std::fmt::Arguments<'_>) -> &'a [u8] {
    buf.clear();
    // Writing into a String cannot fail.
    let _ = std::fmt::Write::write_fmt(buf, args);
    buf.as_bytes()
}

/// Writes a fresh probe id at the front of a padded datagram, truncated to
/// the payload as the slice fills.
pub(super) fn stamp_probe_header(padded: &mut [u8]) {
    let mut front = padded;
    let _ = std::io::Write::write_fmt(
        &mut front,
        format_args!("load:datagram:{}:", next_probe_id()),
    );
}

async fn read_stream_to_end(
    recv: &mut wtransport::RecvStream,
) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
    let mut buf = [0u8; 1024];
    let mut out = Vec::new();
    loop {
        match recv.read(&mut buf).await? {
            Some(n) => out.extend_from_slice(&buf[..n]),
            None => return Ok(out),
        }
    }
}

async fn run_datagram_echo_probe(
    conn: &wtransport::Connection,
    counters: &Counters,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let payload = format!("{PROBE_DATAGRAM_PREFIX}{}", next_probe_id()).into_bytes();
    conn.send_datagram(&payload)?;
    if let Some(stats) = &counters.soak {
        stats.probe_sends.fetch_add(1, Ordering::Relaxed);
    }
    counters.datagrams_sent.fetch_add(1, Ordering::Relaxed);
    let received = tokio::time::timeout(probe_timeout(), conn.receive_datagram()).await??;
    if received.as_ref() != payload.as_slice() {
        return Err("datagram echo mismatch".into());
    }
    counters.datagram_echo_ok.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

async fn run_uni_echo_probe(
    conn: &wtransport::Connection,
    counters: &Counters,
    join: Option<&join_diagnostics::TaskJoinRecord>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let payload = format!("{PROBE_UNI_ECHO_PREFIX}{}", next_probe_id()).into_bytes();
    let opening = {
        if let Some(record) = join {
            record.mark(join_diagnostics::PROBE_UNI_OPEN);
        }
        conn.open_uni().await?
    };
    if let Some(record) = join {
        record.mark(join_diagnostics::PROBE_UNI_OPENING);
    }
    let mut send = opening.await?;
    if let Some(record) = join {
        record.mark(join_diagnostics::PROBE_UNI);
    }
    counters.streams_opened.fetch_add(1, Ordering::Relaxed);
    send.write_all(&payload).await?;
    send.finish().await?;
    let mut recv = tokio::time::timeout(probe_timeout(), conn.accept_uni()).await??;
    let echoed = read_stream_to_end(&mut recv).await?;
    if echoed != payload {
        return Err("uni echo mismatch".into());
    }
    counters.uni_echo_ok.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

async fn run_bidi_echo_probe(
    conn: &wtransport::Connection,
    counters: &Counters,
    join: Option<&join_diagnostics::TaskJoinRecord>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let payload = format!("{PROBE_BIDI_ECHO_PREFIX}{}", next_probe_id()).into_bytes();
    let opening = {
        if let Some(record) = join {
            record.mark(join_diagnostics::PROBE_BIDI_OPEN);
        }
        conn.open_bi().await?
    };
    if let Some(record) = join {
        record.mark(join_diagnostics::PROBE_BIDI_OPENING);
    }
    let (mut send, mut recv) = opening.await?;
    if let Some(record) = join {
        record.mark(join_diagnostics::PROBE_BIDI);
    }
    counters.streams_opened.fetch_add(1, Ordering::Relaxed);
    send.write_all(&payload).await?;
    send.finish().await?;
    let echoed = read_stream_to_end(&mut recv).await?;
    if echoed != payload {
        return Err("bidi echo mismatch".into());
    }
    counters.bidi_echo_ok.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

async fn run_bidi_reset_probe(
    conn: &wtransport::Connection,
    counters: &Counters,
    join: Option<&join_diagnostics::TaskJoinRecord>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let payload = format!("{PROBE_BIDI_RESET_PREFIX}{}", next_probe_id()).into_bytes();
    let opening = {
        if let Some(record) = join {
            record.mark(join_diagnostics::PROBE_BIDI_OPEN);
        }
        conn.open_bi().await?
    };
    if let Some(record) = join {
        record.mark(join_diagnostics::PROBE_BIDI_OPENING);
    }
    let (mut send, mut recv) = opening.await?;
    if let Some(record) = join {
        record.mark(join_diagnostics::PROBE_BIDI_RESET);
    }
    counters.streams_opened.fetch_add(1, Ordering::Relaxed);
    send.write_all(&payload).await?;
    send.finish().await?;
    let mut buf = [0u8; 32];
    match tokio::time::timeout(probe_timeout(), recv.read(&mut buf)).await {
        Ok(Err(_)) => {
            counters.stream_reset_ok.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        Ok(Ok(_)) => Err("expected bidi reset error".into()),
        Err(_) => Err("timed out waiting for bidi reset".into()),
    }
}

async fn run_stop_sending_probe(
    conn: &wtransport::Connection,
    counters: &Counters,
    join: Option<&join_diagnostics::TaskJoinRecord>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let payload = format!("{PROBE_UNI_STOP_PREFIX}{}:payload", next_probe_id()).into_bytes();
    let opening = {
        if let Some(record) = join {
            record.mark(join_diagnostics::PROBE_UNI_OPEN);
        }
        conn.open_uni().await?
    };
    if let Some(record) = join {
        record.mark(join_diagnostics::PROBE_UNI_OPENING);
    }
    let mut send = opening.await?;
    if let Some(record) = join {
        record.mark(join_diagnostics::PROBE_STOP_SENDING);
    }
    counters.streams_opened.fetch_add(1, Ordering::Relaxed);
    send.write_all(&payload).await?;
    match tokio::time::timeout(probe_timeout(), send.stopped()).await {
        Ok(StreamWriteError::Stopped(_)) => {
            counters.stop_sending_ok.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        Ok(other) => Err(format!("expected stop_sending, got {other:?}").into()),
        Err(_) => Err("timed out waiting for stop_sending".into()),
    }
}

pub(super) async fn run_probe_suite(
    conn: &wtransport::Connection,
    counters: &Counters,
    join: Option<&join_diagnostics::TaskJoinRecord>,
) {
    // Per-operation probe phases: while a probe await stalls, the last
    // observed phase names the exact operation (and, for stream opens,
    // whether open_*() or the opening-await is parked).
    if let Some(stats) = &counters.soak {
        stats.probes.fetch_add(1, Ordering::Relaxed);
        stats.datagrams.begin();
    }
    if let Some(record) = join {
        record.mark(join_diagnostics::PROBE_DATAGRAM);
    }
    let datagram = run_datagram_echo_probe(conn, counters).await;
    if let Some(stats) = &counters.soak {
        stats.datagrams.finish(datagram.is_ok());
    }
    if let Err(e) = datagram {
        counters.datagrams_err.fetch_add(1, Ordering::Relaxed);
        eprintln!("load-client: datagram probe failed: {e}");
    }
    if let Some(stats) = &counters.soak {
        // Joined probe suites always attempt all four operations.
        for _ in 0..4 {
            stats.streams.begin();
        }
    }
    // Block expressions keep the array's original left-to-right evaluation
    // order: each mark runs immediately before its helper is awaited.
    for result in [
        {
            if let Some(record) = join {
                record.mark(join_diagnostics::PROBE_UNI);
            }
            run_uni_echo_probe(conn, counters, join).await
        },
        {
            if let Some(record) = join {
                record.mark(join_diagnostics::PROBE_BIDI);
            }
            run_bidi_echo_probe(conn, counters, join).await
        },
        {
            if let Some(record) = join {
                record.mark(join_diagnostics::PROBE_BIDI_RESET);
            }
            run_bidi_reset_probe(conn, counters, join).await
        },
        {
            if let Some(record) = join {
                record.mark(join_diagnostics::PROBE_STOP_SENDING);
            }
            run_stop_sending_probe(conn, counters, join).await
        },
    ] {
        if let Some(stats) = &counters.soak {
            stats.streams.finish(result.is_ok());
        }
        if let Err(e) = result {
            counters.streams_err.fetch_add(1, Ordering::Relaxed);
            eprintln!("load-client: stream probe failed: {e}");
        }
    }
}

pub(super) fn valid_echo(data: &[u8], id: &str, sent: u64, in_window: bool) -> bool {
    in_window
        && std::str::from_utf8(data)
            .ok()
            .and_then(|v| v.strip_prefix(id))
            .and_then(|v| v.strip_prefix(':'))
            .and_then(|v| v.parse::<u64>().ok().filter(|n| n.to_string() == v))
            .is_some_and(|seq| seq < sent)
}
