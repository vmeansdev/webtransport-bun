use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Requested {
    UserInteractive,
    UserInitiated,
}

pub(crate) fn parse(raw: Option<&str>) -> Result<Option<Requested>, String> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some("user-interactive") => Ok(Some(Requested::UserInteractive)),
        Some("user-initiated") => Ok(Some(Requested::UserInitiated)),
        Some(other) => Err(format!(
            "mmo-client: MMO_CLIENT_QOS must be user-interactive or user-initiated, got '{other}'"
        )),
    }
}

static REQUESTED: OnceLock<Option<Requested>> = OnceLock::new();

/// Records the requested class. `main` calls this before any thread applies
/// or reports it, so a bad value is refused on every platform before work.
pub(crate) fn init(raw: Option<&str>) -> Result<(), String> {
    let requested = parse(raw)?;
    let _ = REQUESTED.set(requested);
    Ok(())
}

fn requested() -> Option<Requested> {
    REQUESTED.get().copied().flatten()
}

/// The class the main thread reports after `apply_self`, captured once
/// so the report reflects the thread that produced it.
static MAIN_ACHIEVED: OnceLock<String> = OnceLock::new();

#[cfg(target_os = "macos")]
fn class_name(class: u32) -> &'static str {
    use libc::qos_class_t as Qos;
    match class {
        raw if raw == Qos::QOS_CLASS_USER_INTERACTIVE as u32 => "user-interactive",
        raw if raw == Qos::QOS_CLASS_USER_INITIATED as u32 => "user-initiated",
        raw if raw == Qos::QOS_CLASS_DEFAULT as u32 => "default",
        raw if raw == Qos::QOS_CLASS_UTILITY as u32 => "utility",
        raw if raw == Qos::QOS_CLASS_BACKGROUND as u32 => "background",
        _ => "unspecified",
    }
}

#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "pthread QoS calls have no std equivalent; each block makes one documented call"
)]
fn read_self() -> String {
    // Read as an integer: libc's type is a Rust enum, and a class it does not
    // list would be an invalid value.
    let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED as u32;
    let mut priority: libc::c_int = 0;
    // SAFETY: pthread_self has no preconditions and names the calling thread.
    let this = unsafe { libc::pthread_self() };
    // SAFETY: `this` is the live calling thread, both out-pointers are locals,
    // and `qos_class_t` is a 32-bit integer in C.
    let rc =
        unsafe { libc::pthread_get_qos_class_np(this, (&raw mut class).cast(), &mut priority) };
    if rc != 0 {
        return format!("{{\"error\":{rc}}}");
    }
    format!(
        "{{\"class\":\"{}\",\"relativePriority\":{priority}}}",
        class_name(class)
    )
}

#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "pthread QoS calls have no std equivalent; each block makes one documented call"
)]
pub(crate) fn apply_self() {
    let Some(requested) = requested() else {
        let _ = MAIN_ACHIEVED.set(read_self());
        return;
    };
    let class = match requested {
        Requested::UserInteractive => libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
        Requested::UserInitiated => libc::qos_class_t::QOS_CLASS_USER_INITIATED,
    };
    // SAFETY: affects only the calling thread and takes no pointers.
    let rc = unsafe { libc::pthread_set_qos_class_self_np(class, 0) };
    if rc != 0 {
        eprintln!("mmo-client: pthread_set_qos_class_self_np failed: {rc}");
    }
    let _ = MAIN_ACHIEVED.set(read_self());
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn apply_self() {
    let _ = MAIN_ACHIEVED.set("null".to_string());
}

pub(crate) fn report_json() -> String {
    let requested = match requested() {
        None => "null".to_string(),
        Some(Requested::UserInteractive) => "\"user-interactive\"".to_string(),
        Some(Requested::UserInitiated) => "\"user-initiated\"".to_string(),
    };
    let supported = cfg!(target_os = "macos");
    let achieved = MAIN_ACHIEVED
        .get()
        .cloned()
        .unwrap_or_else(|| "null".to_string());
    format!(
        "{{\"requested\":{requested},\"supported\":{supported},\"mainThreadAchieved\":{achieved}}}"
    )
}

#[cfg(test)]
mod tests {
    use super::{REQUESTED, Requested, init, parse, requested};

    #[test]
    fn parses_only_the_two_classes() {
        assert_eq!(parse(None), Ok(None));
        assert_eq!(parse(Some("")), Ok(None));
        assert_eq!(
            parse(Some("user-interactive")),
            Ok(Some(Requested::UserInteractive))
        );
        assert_eq!(
            parse(Some(" user-initiated ")),
            Ok(Some(Requested::UserInitiated))
        );
        assert!(parse(Some("background")).is_err());
        assert!(parse(Some("UserInteractive")).is_err());
    }

    #[test]
    fn a_refused_class_is_never_recorded() {
        // `requested()` reads an unset slot and a recorded `None` alike, so
        // check the slot itself and that a valid class can still be recorded.
        assert!(init(Some("background")).is_err());
        assert_eq!(REQUESTED.get(), None, "a refused class filled the slot");
        init(Some("user-initiated")).expect("a valid class after a refusal");
        assert_eq!(
            requested(),
            Some(Requested::UserInitiated),
            "the class recorded after a refusal"
        );
    }
}
