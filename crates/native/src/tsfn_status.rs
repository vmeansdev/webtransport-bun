//! Reporting a JavaScript callback that could not be delivered.

use crate::runtime_events::{log_expected_closes, report_stderr};

#[cfg(test)]
static TSFN_DELIVERY_FAILURE_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

pub(crate) fn report_tsfn_status(context: &str, status: napi::Status) {
    if status == napi::Status::Ok {
        return;
    }
    #[cfg(test)]
    {
        TSFN_DELIVERY_FAILURE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(message) = tsfn_status_message(context, status, log_expected_closes()) {
        report_stderr!("{message}");
    }
}

/// What a failed callback delivery prints. `Closing` means the callback's
/// JavaScript environment is being torn down (a worker terminated with a live
/// session): expected, so it prints only when expected closes are asked for.
fn tsfn_status_message(context: &str, status: napi::Status, log_expected: bool) -> Option<String> {
    match status {
        napi::Status::Ok => None,
        napi::Status::Closing if !log_expected => None,
        napi::Status::Closing => Some(format!(
            "webtransport-native: {context} callback not delivered: environment closing (expected)"
        )),
        _ => Some(format!(
            "webtransport-native: {context} callback delivery failed: {status:?}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn report_tsfn_status_counts_failures_only() {
        TSFN_DELIVERY_FAILURE_COUNT.store(0, Ordering::Relaxed);
        report_tsfn_status("test", napi::Status::Ok);
        assert_eq!(TSFN_DELIVERY_FAILURE_COUNT.load(Ordering::Relaxed), 0);
        report_tsfn_status("test", napi::Status::QueueFull);
        assert_eq!(TSFN_DELIVERY_FAILURE_COUNT.load(Ordering::Relaxed), 1);
        report_tsfn_status("test", napi::Status::Closing);
        assert_eq!(TSFN_DELIVERY_FAILURE_COUNT.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn a_callback_refused_because_its_environment_is_closing_is_reported_only_on_request() {
        // A worker torn down with a live session refuses every queued callback
        // with Closing: an expected teardown, so the application's stderr stays
        // quiet unless expected closes are asked for. Any other status is printed.
        assert_eq!(
            tsfn_status_message("on_closed", napi::Status::Closing, false),
            None
        );
        assert_eq!(
            tsfn_status_message("on_closed", napi::Status::Closing, true).as_deref(),
            Some(
                "webtransport-native: on_closed callback not delivered: environment closing (expected)"
            )
        );
        assert_eq!(
            tsfn_status_message("on_closed", napi::Status::QueueFull, false).as_deref(),
            Some("webtransport-native: on_closed callback delivery failed: QueueFull")
        );
        assert_eq!(
            tsfn_status_message("on_closed", napi::Status::Ok, true),
            None
        );
    }
}
