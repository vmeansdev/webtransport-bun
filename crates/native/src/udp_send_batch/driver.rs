//! Batch send state machine and stored error helper.

use super::*;

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SendBatchOutcome {
    Complete {
        sent: usize,
    },
    CongestionDropped {
        sent: usize,
        dropped: usize,
    },
    Fallback {
        sent: usize,
        offset: usize,
    },
    Error {
        sent: usize,
        remaining: usize,
        error: StoredError,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StoredError {
    pub(super) kind: io::ErrorKind,
    raw: Option<i32>,
}

impl StoredError {
    pub(super) fn capture(error: &io::Error) -> Self {
        Self {
            kind: error.kind(),
            raw: error.raw_os_error(),
        }
    }
    pub(super) fn to_io(self) -> io::Error {
        self.raw
            .map(io::Error::from_raw_os_error)
            .unwrap_or_else(|| io::Error::new(self.kind, "UDP batch output terminated"))
    }
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn drive_send_batch<S, W>(
    total: usize,
    mode: SendEagainMode,
    mut send: S,
    mut wait_writable: W,
) -> SendBatchOutcome
where
    S: FnMut(usize, usize) -> io::Result<usize>,
    W: FnMut() -> io::Result<()>,
{
    let mut offset = 0usize;
    while offset < total {
        match send(offset, total - offset) {
            Ok(sent) if sent == 0 || sent > total - offset => {
                return SendBatchOutcome::Error {
                    sent: offset,
                    remaining: total - offset,
                    error: StoredError::capture(&io::ErrorKind::WriteZero.into()),
                };
            }
            Ok(sent) => offset += sent,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            // sendmmsg reports an error only for the first message it was
            // given: that one is skipped, the rest are sent.
            Err(error) if is_oversized(&error) => {
                OVERSIZED.fetch_add(1, Ordering::Relaxed);
                offset += 1;
            }
            // Before the transient arm, which also takes EINVAL: a refused
            // GSO batch is retried one segment at a time, and only a segment
            // the fallback cannot send either is dropped.
            Err(error)
                if error.kind() == io::ErrorKind::InvalidInput
                    || error.raw_os_error() == Some(EIO_RAW_OS_ERROR) =>
            {
                return SendBatchOutcome::Fallback {
                    sent: offset,
                    offset,
                };
            }
            Err(error) if is_transient(&error) => {
                TRANSIENT_DROPPED.fetch_add(1, Ordering::Relaxed);
                offset += 1;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => match mode {
                SendEagainMode::Wait => {
                    if let Err(error) = wait_writable() {
                        return SendBatchOutcome::Error {
                            sent: offset,
                            remaining: total - offset,
                            error: StoredError::capture(&error),
                        };
                    }
                }
                SendEagainMode::Drop => {
                    return SendBatchOutcome::CongestionDropped {
                        sent: offset,
                        dropped: total - offset,
                    };
                }
            },
            Err(error) => {
                return SendBatchOutcome::Error {
                    sent: offset,
                    remaining: total - offset,
                    error: StoredError::capture(&error),
                };
            }
        }
    }
    SendBatchOutcome::Complete { sent: offset }
}
