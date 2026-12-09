use super::phase_barrier_ready_name;

#[test]
fn distinct_parties_get_distinct_ready_files() {
    let a = phase_barrier_ready_name("scan-1", "client-0");
    let b = phase_barrier_ready_name("scan-1", "client-1");
    assert_ne!(a, b);
    assert_eq!(a, "scan-1.client-0.ready");
    // The default party is the role, which keeps the old file name.
    assert_eq!(
        phase_barrier_ready_name("scan-1", "realm"),
        "scan-1.realm.ready"
    );
}
