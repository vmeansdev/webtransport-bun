use super::*;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Close code the native server sends when it refuses a session at
/// `maxSessions` (`LIMIT_EXCEEDED_CLOSE_CODE` in crates/native/src/lib.rs).
const LIMIT_EXCEEDED_CLOSE_CODE: u64 = 3992;

/// After a stream or datagram on a just-accepted session fails, wait briefly
/// for the session's close reason: at capacity the server closes it with
/// E_LIMIT_EXCEEDED, and that close can arrive after the client's first
/// stream already failed with "not connected".
pub(super) async fn refused_after_accept(conn: &wtransport::Connection) -> bool {
    match tokio::time::timeout(Duration::from_millis(500), conn.closed()).await {
        Ok(reason) => is_admission_refusal(&reason),
        Err(_) => false,
    }
}

/// A capacity refusal can arrive after CONNECT succeeded. Every terminal
/// branch must reclassify that attempt exactly once to avoid charging it as
/// both an admitted connection and a refusal.
pub(super) fn count_refused_after_accept(counters: &Counters, detail: &dyn std::fmt::Display) {
    counters.sessions_ok.fetch_sub(1, Ordering::Relaxed);
    counters.sessions_err.fetch_add(1, Ordering::Relaxed);
    eprintln!("load-client: session refused after CONNECT accept: {detail}");
}

pub(super) fn is_admission_refusal(reason: &wtransport::error::ConnectionError) -> bool {
    matches!(
        reason,
        wtransport::error::ConnectionError::ApplicationClosed(close)
            if close.code().into_inner() == LIMIT_EXCEEDED_CLOSE_CODE
    )
}
