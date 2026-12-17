use super::*;

#[test]
fn guard_counts_while_alive_and_releases_on_drop() {
    let owner = u64::MAX - 101;
    let ops = owner_ops(owner);
    assert_eq!(owner_pending(owner), 0);
    let guard = AsyncOpGuard::new(&ops, AsyncOpKind::Datagram);
    assert_eq!(owner_pending(owner), 1);
    assert_eq!(owner_breakdown(owner), "datagram=1");
    let other = AsyncOpGuard::new(&ops, AsyncOpKind::Stream);
    assert_eq!(owner_pending(owner), 2);
    assert_eq!(owner_breakdown(owner), "datagram=1 stream=1");
    drop(guard);
    drop(other);
    assert_eq!(owner_pending(owner), 0);
    assert_eq!(owner_breakdown(owner), "none");
    forget_owner(owner);
    assert!(!OWNERS.contains_key(&owner));
    assert_eq!(owner_pending(owner), 0);
}

#[test]
fn orphan_counter_identity_survives_forget() {
    let orphan = orphan_ops();
    forget_owner(ORPHAN_OWNER);
    assert!(Arc::ptr_eq(&orphan, &orphan_ops()));
}

#[test]
fn forget_owner_keeps_blocks_that_still_have_work() {
    let owner = u64::MAX - 102;
    let ops = owner_ops(owner);
    let guard = AsyncOpGuard::new(&ops, AsyncOpKind::Lifecycle);
    forget_owner(owner);
    assert_eq!(owner_pending(owner), 1);
    drop(guard);
    forget_owner(owner);
}
#[test]
fn registered_owner_identity_and_isolation() {
    let a = u64::MAX - 103;
    let b = u64::MAX - 104;
    let first = owner_ops(a);
    let again = owner_ops(a);
    let second = owner_ops(b);
    assert!(Arc::ptr_eq(&first, &again), "same owner registration");
    assert!(!Arc::ptr_eq(&first, &second), "distinct owner registration");
    {
        let registered = OWNERS.get(&a).expect("registered first owner");
        assert!(
            Arc::ptr_eq(registered.value(), &first),
            "map owns first block"
        );
    }
    let guard = AsyncOpGuard::new(&first, AsyncOpKind::Datagram);
    assert_eq!(owner_pending(a), 1, "first owner pending");
    assert_eq!(owner_pending(b), 0, "second owner remains idle");
    assert_eq!(owner_breakdown(b), "none", "second owner remains clear");
    drop(guard);
    forget_owner(a);
    forget_owner(b);
    assert!(!OWNERS.contains_key(&a), "first owner removed");
    assert!(!OWNERS.contains_key(&b), "second owner removed");
}

#[test]
fn owner_counts_equal_and_asymmetric_with_each_drop() {
    let owner = u64::MAX - 105;
    let ops = owner_ops(owner);
    let d1 = AsyncOpGuard::new(&ops, AsyncOpKind::Datagram);
    let d2 = AsyncOpGuard::new(&ops, AsyncOpKind::Datagram);
    let s = AsyncOpGuard::new(&ops, AsyncOpKind::Stream);
    let l = AsyncOpGuard::new(&ops, AsyncOpKind::Lifecycle);
    assert_eq!(owner_pending(owner), 4, "asymmetric total");
    assert_eq!(
        owner_breakdown(owner),
        "datagram=2 stream=1 lifecycle=1",
        "asymmetric breakdown"
    );
    drop(d2);
    assert_eq!(owner_pending(owner), 3, "equal total");
    assert_eq!(
        owner_breakdown(owner),
        "datagram=1 stream=1 lifecycle=1",
        "equal breakdown"
    );
    drop(s);
    assert_eq!(owner_pending(owner), 2, "stream drop total");
    assert_eq!(
        owner_breakdown(owner),
        "datagram=1 lifecycle=1",
        "stream drop breakdown"
    );
    drop(d1);
    assert_eq!(owner_pending(owner), 1, "datagram drop total");
    assert_eq!(
        owner_breakdown(owner),
        "lifecycle=1",
        "datagram drop breakdown"
    );
    drop(l);
    assert_eq!(owner_pending(owner), 0, "final total");
    assert_eq!(owner_breakdown(owner), "none", "final breakdown");
    forget_owner(owner);
    assert!(!OWNERS.contains_key(&owner), "finished owner removed");
}

#[test]
fn absent_lookups_do_not_register_an_owner() {
    let owner = u64::MAX - 106;
    assert!(!OWNERS.contains_key(&owner), "initially absent");
    assert_eq!(owner_pending(owner), 0, "absent pending");
    assert!(
        !OWNERS.contains_key(&owner),
        "pending lookup does not register"
    );
    assert_eq!(owner_breakdown(owner), "none", "absent breakdown");
    assert!(
        !OWNERS.contains_key(&owner),
        "breakdown lookup does not register"
    );
    forget_owner(owner);
    assert!(!OWNERS.contains_key(&owner), "forget absent stays absent");
}

#[test]
fn forget_busy_preserves_registration_until_last_guard_drops() {
    let owner = u64::MAX - 107;
    let ops = owner_ops(owner);
    let guard = AsyncOpGuard::new(&ops, AsyncOpKind::Lifecycle);
    forget_owner(owner);
    {
        let registered = OWNERS.get(&owner).expect("busy owner retained");
        assert!(
            Arc::ptr_eq(registered.value(), &ops),
            "busy identity retained"
        );
    }
    assert_eq!(owner_pending(owner), 1, "busy pending retained");
    assert_eq!(
        owner_breakdown(owner),
        "lifecycle=1",
        "busy breakdown retained"
    );
    drop(guard);
    assert!(
        OWNERS.contains_key(&owner),
        "idle registration before forget"
    );
    forget_owner(owner);
    assert!(!OWNERS.contains_key(&owner), "idle owner removed");
    assert_eq!(owner_pending(owner), 0, "removed pending");
    assert_eq!(owner_breakdown(owner), "none", "removed breakdown");
    assert!(!OWNERS.contains_key(&owner), "removed lookups stay absent");
}
#[test]
fn registration_map_owns_returned_block() {
    let owner = u64::MAX - 108;
    let ops = owner_ops(owner);
    {
        let registered = OWNERS.get(&owner).expect("registration map owns block");
        assert!(
            Arc::ptr_eq(registered.value(), &ops),
            "registration map owns block"
        );
    }
    forget_owner(owner);
    assert!(!OWNERS.contains_key(&owner), "registration map cleaned");
}
