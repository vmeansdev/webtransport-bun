//! What a failed connect is called.

use crate::error::{WtCode, WtError};

/// Turn a failed WebTransport connect into its stable code. Shared by the
/// dedicated and the pooled connect paths.
pub(crate) fn map_connecting_error(err: wtransport::error::ConnectingError) -> WtError {
    use wtransport::error::{ConnectingError, ConnectionError};
    match err {
        // Certificate verification failed on either side (unknown issuer,
        // name mismatch, a server with no certificate for the requested SNI):
        // the handshake ended with a QUIC CRYPTO_ERROR.
        ConnectingError::ConnectionError(conn_err) if conn_err.is_tls_handshake_failure() => {
            WtError::new(WtCode::ETls, format!("TLS handshake failed: {conn_err}"))
        }
        ConnectingError::SessionRejected => WtError::new(
            WtCode::ERateLimited,
            "server rejected WebTransport session request".to_string(),
        ),
        // A server at maxHandshakesInFlight answers CONNECTION_REFUSED. It is
        // the same transient admission signal as a maxSessions close, so it
        // gets the same code, which callers already retry with backoff.
        ConnectingError::ConnectionError(ConnectionError::ConnectionClosed(close))
            if close.is_connection_refused() =>
        {
            WtError::new(
                WtCode::ELimitExceeded,
                "server refused the connection (admission limit; retry with backoff)".to_string(),
            )
        }
        // A server closing the connection before the handshake completed (a
        // native server shutting down does) sends its application close as a
        // bare APPLICATION_ERROR: QUIC carries no code or reason that early.
        ConnectingError::ConnectionError(ConnectionError::ConnectionClosed(close))
            if close.is_application_close_in_handshake() =>
        {
            WtError::new(
                WtCode::ESessionClosed,
                "the server closed the connection during the handshake".to_string(),
            )
        }
        other => WtError::foreign(other.to_string()),
    }
}
