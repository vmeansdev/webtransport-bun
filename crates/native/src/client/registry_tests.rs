//! Sessions between a connect and JavaScript: callbacks that fail, connects
//! that panic, and environments that go away.

use super::*;
use crate::client::connect_napi::{parse_connect_request, take_client_session_inner};
use crate::client::detached::DetachedPeer;
use crate::client::env_teardown::{SessionTeardown, forget, is_noted, note_open, release_env};
use crate::test_support::{diagnostic_child, run_exact_child};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn session(id: &str) -> (ClientSession, DetachedPeer) {
    ClientSession::detached(crate::host::engine(), id)
}

fn is_registered(id: &str) -> bool {
    CLIENT_HANDLE_REGISTRY
        .lock()
        .expect("registry lock")
        .contains_key(id)
}

/// The retain knob is process-wide, so this runs alone in a child process:
/// in the shared test process another test's datagram may have filled it.
#[test]
fn connect_resolves_the_retain_knob_before_the_session_moves_off_the_js_thread() {
    use crate::client::retain_knob_resolved;
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_none() {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.env("WT_TEST_DIAGNOSTIC_CHILD", "1");
        run_exact_child(
            command,
            std::thread::current().name().unwrap(),
            Duration::from_secs(15),
        )
        .unwrap_or_else(|reason| panic!("{reason}"));
        return;
    }
    assert!(
        !retain_knob_resolved(),
        "the child resolved the knob before connect"
    );
    parse_connect_request("{}").expect("valid options");
    assert!(
        retain_knob_resolved(),
        "retain knob unresolved after connect"
    );
}

/// The close a session gets when its connect callback ends in `status`.
async fn failed_callback_close(status: napi::Status) -> (u32, String) {
    let id = format!("delivery-failure-client-{status:?}");
    let (handle, mut peer) = session(&id);
    let insertion = insert_registry_entry(&CLIENT_HANDLE_REGISTRY, handle);
    assert!(!insertion.poison_recovered);

    handle_connect_callback_status(Some(&id), status);

    assert!(peer.is_closed());
    assert!(!is_registered(&id));
    tokio::time::timeout(Duration::from_secs(1), peer.closes.changed())
        .await
        .expect("close signal deadline")
        .expect("close signal");
    peer.closes.borrow_and_update().clone()
}

#[tokio::test]
async fn delivery_failure_removes_registry_entry_and_signals_close() {
    let (code, reason) = failed_callback_close(napi::Status::Closing).await;
    // The environment is going away, as on the cleanup-hook path: a quiet
    // close, not an internal error sent to the peer.
    assert_eq!((code, reason.as_str()), (0, ""));
}

#[tokio::test]
async fn a_connect_callback_that_fails_for_another_reason_closes_with_e_internal() {
    let (code, reason) = failed_callback_close(napi::Status::QueueFull).await;
    assert_eq!(code, 0);
    assert!(reason.starts_with("E_INTERNAL:"), "{reason}");
    assert!(reason.contains("connect callback"), "{reason}");
    assert!(reason.contains("QueueFull"), "{reason}");
}

#[test]
fn remove_registry_entry_recovers_poison_and_removes_entry() {
    let id = "poisoned-entry";
    let (handle, _peer) = session(id);
    let registry = Mutex::new(HashMap::from([(id.to_string(), handle)]));
    crate::panic_guard::poison(&registry);

    let removal = remove_registry_entry(&registry, id);
    assert!(removal.poison_recovered);
    assert!(removal.value.is_some());
    let remaining = registry.lock().unwrap_or_else(|e| e.into_inner());
    assert!(!remaining.contains_key(id));
}

/// Counts what an environment's teardown takes back from a session.
#[derive(Default)]
struct TeardownCallback(AtomicUsize);

impl crate::tsfn_slot::Abandon for TeardownCallback {
    fn abandon(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn noted_session(id: &str, env_key: usize) -> (DetachedPeer, Arc<TeardownCallback>) {
    let (handle, peer) = session(id);
    let callback = Arc::new(TeardownCallback::default());
    let teardown = SessionTeardown {
        close: handle.close_signal(),
        callbacks: vec![Arc::clone(&callback) as Arc<dyn crate::tsfn_slot::Abandon>],
    };
    note_open(id, env_key, teardown);
    assert!(!insert_registry_entry(&CLIENT_HANDLE_REGISTRY, handle).poison_recovered);
    (peer, callback)
}

/// A torn-down environment closes every session it still holds: one whose
/// connect callback never ran is closed and dropped from the registry, and
/// one JavaScript took is told to close, since a runtime that never finalizes
/// the handle (Deno 2.9) would never drop its close signal. Each session's
/// callbacks are taken back first. Another environment's session is left be.
#[test]
fn an_environment_teardown_closes_every_session_it_still_holds() {
    let env_key = 0x5eed_usize;
    let (untaken, untaken_callback) = noted_session("teardown-untaken", env_key);
    let (mut taken, taken_callback) = noted_session("teardown-taken", env_key);
    let (mut other, other_callback) = noted_session("teardown-other-env", 0x5eee);
    let held = take_client_session_inner("teardown-taken".into()).expect("the taken handle");
    assert!(
        is_noted("teardown-taken"),
        "a taken live session stays noted"
    );

    release_env(env_key);

    assert!(!is_registered("teardown-untaken"));
    assert!(untaken.is_closed(), "the untaken one closes");
    assert!(
        taken.closes.has_changed().expect("close signal"),
        "the taken session is told to close"
    );
    assert_eq!(taken.closes.borrow_and_update().0, 0);
    for (callback, label) in [(&untaken_callback, "untaken"), (&taken_callback, "taken")] {
        assert_eq!(
            callback.0.load(Ordering::SeqCst),
            1,
            "{label} callbacks taken back"
        );
    }
    assert!(!is_noted("teardown-untaken") && !is_noted("teardown-taken"));
    assert!(
        is_noted("teardown-other-env"),
        "another environment's is left be"
    );
    assert_eq!(other_callback.0.load(Ordering::SeqCst), 0);
    assert!(!other.closes.has_changed().expect("other close signal"));
    drop(held);
    let _ = other.closes.borrow_and_update();
    forget("teardown-other-env");
    remove_client_registry_entry("teardown-other-env");
}

/// A session leaves its environment's keeping when it ends taken, or when it
/// is taken after it ended; an untaken one that ends stays noted, so the
/// teardown can still drop it from the registry if the take never comes.
#[test]
fn a_session_is_forgotten_once_it_has_ended_and_been_taken() {
    let env_key = 0x5eef_usize;
    let (ends_taken, _callback) = noted_session("teardown-ends-taken", env_key);
    let (ends_untaken, _callback) = noted_session("teardown-ends-untaken", env_key);

    let _held = take_client_session_inner("teardown-ends-taken".into()).expect("take");
    assert!(is_noted("teardown-ends-taken"), "live after its take");
    ends_taken.end();
    note_session_ended("teardown-ends-taken");
    assert!(
        !is_noted("teardown-ends-taken"),
        "forgotten when it ends taken"
    );

    ends_untaken.end();
    note_session_ended("teardown-ends-untaken");
    assert!(
        is_noted("teardown-ends-untaken"),
        "an untaken end stays noted"
    );
    let _late = take_client_session_inner("teardown-ends-untaken".into()).expect("take");
    assert!(
        !is_noted("teardown-ends-untaken"),
        "forgotten when taken after it ended"
    );
}

#[test]
fn callback_cleanup_reports_only_recovered_registry_poison() {
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_some() {
        handle_connect_callback_status(Some("healthy-control"), napi::Status::Closing);
        crate::panic_guard::poison(&CLIENT_HANDLE_REGISTRY);
        assert!(CLIENT_HANDLE_REGISTRY.is_poisoned());
        handle_connect_callback_status(Some("poisoned-control"), napi::Status::Closing);
        return;
    }
    let stderr = diagnostic_child(false);
    let diagnostics: Vec<_> = stderr
        .lines()
        .filter(|line| line.contains("client handle registry mutex was poisoned"))
        .collect();
    assert_eq!(
        diagnostics,
        [
            "webtransport-native: connect callback cleanup client handle registry mutex was poisoned; recovered entry mutation for poisoned-control"
        ]
    );
}

#[test]
fn teardown_reports_only_recovered_registry_poison() {
    let note_untaken = |id: &str, env_key| {
        let session = SessionTeardown {
            close: std::sync::Weak::new(),
            callbacks: Vec::new(),
        };
        note_open(id, env_key, session);
    };
    if std::env::var_os("WT_TEST_DIAGNOSTIC_CHILD").is_some() {
        note_untaken("healthy-teardown", 1);
        release_env(1);
        crate::panic_guard::poison(&CLIENT_HANDLE_REGISTRY);
        assert!(CLIENT_HANDLE_REGISTRY.is_poisoned());
        note_untaken("poisoned-teardown", 2);
        release_env(2);
        release_env(2);
        return;
    }
    let stderr = diagnostic_child(false);
    let diagnostics: Vec<_> = stderr
        .lines()
        .filter(|line| line.contains("client handle registry mutex was poisoned"))
        .collect();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    let recovery = diagnostics[0];
    assert!(recovery.contains("environment teardown"), "{recovery}");
    assert!(
        recovery
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .any(|token| token == "poisoned-teardown"),
        "{recovery}"
    );
}

#[tokio::test]
async fn a_connect_that_panics_after_registering_takes_its_session_back() {
    let id = "connect-panic";
    let (handle, mut peer) = session(id);
    let registered = OnceLock::new();
    let outcome = connect_outcome(&registered, async {
        registered.set(id.to_string()).unwrap();
        insert_registry_entry(&CLIENT_HANDLE_REGISTRY, handle);
        panic!("connect probe");
    })
    .await;
    let ConnectResult::Err(message) = outcome else {
        panic!("a panicked connect must not succeed");
    };
    let message = message.to_string();
    assert_eq!(message, "E_INTERNAL: connect task panicked");
    assert!(!is_registered(id), "nobody can ever take this session");
    assert!(peer.is_closed(), "the session is closed");
    let reason = peer.closes.borrow_and_update().1.clone();
    assert_eq!(reason, message);

    let nothing = connect_outcome(&OnceLock::new(), async { panic!("early probe") }).await;
    assert!(matches!(nothing, ConnectResult::Err(_)));
}
