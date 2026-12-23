use super::{EnvTeardown, register_once};

/// Entries are released by the environment they were noted under, once, and
/// never after their owner forgot them.
#[test]
fn an_environment_releases_only_what_it_still_holds() {
    let teardown = EnvTeardown::<u64, &str>::default();
    teardown.note(1, 10, "kept open");
    teardown.note(2, 10, "closed by its owner");
    teardown.note(3, 11, "another environment's");
    assert_eq!(teardown.count(), 3);

    assert_eq!(teardown.forget(&2), Some("closed by its owner"));
    assert_eq!(teardown.forget(&2), None, "forgotten once");
    assert_eq!(teardown.release(10), [(1, "kept open")]);
    assert!(teardown.release(10).is_empty(), "released once");
    assert!(teardown.is_noted(&3), "another environment's entry stays");
    assert_eq!(teardown.count(), 1, "nothing accumulates");
}

/// A released environment's key may come back for a new environment, which
/// must get a hook of its own.
#[test]
fn a_released_environment_is_hooked_again_when_its_key_returns() {
    let teardown = EnvTeardown::<u64, ()>::default();
    let installed = std::cell::Cell::new(0);
    let install = |_| {
        installed.set(installed.get() + 1);
        Ok::<_, ()>(())
    };
    register_once(&teardown.hooked, 7, install).unwrap();
    register_once(&teardown.hooked, 7, install).unwrap();
    assert_eq!(installed.get(), 1, "one hook per live environment");
    teardown.release(7);
    register_once(&teardown.hooked, 7, install).unwrap();
    assert_eq!(installed.get(), 2, "a reused key is hooked again");
}

#[test]
fn environment_registration_installs_once_and_retries_failed_hooks() {
    let hooked = std::sync::Mutex::new(std::collections::HashSet::new());
    let mut installed = Vec::new();
    let mut install = |key| {
        installed.push(key);
        Ok::<_, &str>(())
    };
    for key in [7, 7, 8] {
        assert_eq!(register_once(&hooked, key, &mut install), Ok(key));
    }
    assert_eq!(installed, [7, 8], "install once per distinct environment");

    let failed = register_once(&hooked, 9, |_| Err::<(), _>("hook refused"));
    assert_eq!(failed, Err("hook refused"));
    register_once(&hooked, 9, |key| {
        installed.push(key);
        Ok::<_, &str>(())
    })
    .unwrap();
    assert_eq!(installed, [7, 8, 9], "retry a failed hook installation");
}
