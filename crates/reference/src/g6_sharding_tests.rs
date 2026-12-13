use super::*;

const BPF_SOURCE: &str = include_str!("../../../examples/quic-lb/steer_by_cid.bpf.c");

#[test]
fn hash_constants_and_cid_len_match_the_bpf_program_text() {
    assert!(BPF_SOURCE.contains("__u32 hash = 0x811c9dc5; // FNV-1a offset basis"));
    let normalized = BPF_SOURCE
        .lines()
        .map(|line| line.split("//").next().unwrap().trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(normalized.contains("for (i = 0; i < 8; i++) { hash ^= dcid[i]; hash *= 0x01000193; } slot = hash % MAX_INSTANCES;"));
    assert!(BPF_SOURCE.contains("__u8 dcid[8];"));
    assert!(BPF_SOURCE.contains("for (i = 0; i < 8; i++) {"));
    assert!(BPF_SOURCE.contains("slot = hash % MAX_INSTANCES;"));
    assert!(BPF_SOURCE.contains("if (dcid_len < 8)"));
    assert!(BPF_SOURCE.contains("#define SERVER_ID_LEN 2"));
    assert!(BPF_SOURCE.contains("#define NONCE_LEN 8"));
    assert!(BPF_SOURCE.contains("#define CID_LEN (1 + SERVER_ID_LEN + NONCE_LEN)"));
    assert!(BPF_SOURCE.contains(
        "if (prefix[UDP_HDR_LEN + 5] != CID_LEN)\n\t\t\treturn place_by_client_dcid(reuse, prefix[UDP_HDR_LEN + 5]);"
    ));
    assert_eq!(SERVER_CID_LEN, 11);
}

/// Vectors produced by compiling the BPF program's loop verbatim as C
/// (`uint32_t hash = 0x811c9dc5; for (i = 0; i < 8; i++) { hash ^= dcid[i];
/// hash *= 0x01000193; }`) on the author's host, 2026-10-06.
#[test]
fn fnv_vectors_match_the_c_reference_bit_for_bit() {
    let vectors: [([u8; 8], u32, u32, u32); 7] = [
        ([0x00; 8], 0x9be1_7165, 1, 21),
        ([0xff; 8], 0x6cae_0a5d, 1, 13),
        (
            [0x4b, 0x56, 0x61, 0x6c, 0x77, 0x82, 0x8d, 0x98],
            0x903a_86f5,
            1,
            5,
        ),
        ([1, 2, 3, 4, 5, 6, 7, 8], 0x2804_678d, 1, 21),
        (
            [0xde, 0xad, 0xbe, 0xef, 0x00, 0x11, 0x22, 0x33],
            0xfd6f_eed7,
            3,
            7,
        ),
        (
            [0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0],
            0x7a05_bbb5,
            1,
            21,
        ),
        (
            [0x07, 0xc3, 0x5a, 0x90, 0x21, 0xee, 0x4d, 0xb8],
            0x16c4_9453,
            3,
            11,
        ),
    ];
    for (prefix, hash, mod4, mod24) in vectors {
        // Only the first eight octets count; the rest of a 20-octet DCID
        // must not move the placement.
        let mut dcid = [0xa5u8; REGISTERED_DCID_LEN];
        dcid[..8].copy_from_slice(&prefix);
        assert_eq!(fnv1a_first8(&dcid), Some(hash), "{prefix:02x?}");
        assert_eq!(placement_slot(&dcid, 4), Some(mod4));
        assert_eq!(placement_slot(&dcid, 24), Some(mod24));
        assert_eq!(placement_slot(&prefix, 4), Some(mod4));
    }
    assert_eq!(server_id_for_slot(0), 1);
    assert_eq!(server_id_for_slot(23), 24);
    assert_eq!(fnv1a_first8(&[0u8; 7]), None);
    assert_eq!(placement_slot(&[0u8; 20], 0), None);
}

#[test]
fn registered_dcid_length_is_hash_placed_and_the_server_cid_length_is_not() {
    assert_eq!(REGISTERED_DCID_LEN, 20);
    assert_ne!(REGISTERED_DCID_LEN, SERVER_CID_LEN);
    assert!(hash_placed(REGISTERED_DCID_LEN));
    assert!(!hash_placed(SERVER_CID_LEN));
    assert!(!hash_placed(7));
}

#[test]
fn targeted_draws_land_on_the_target_slot_with_the_registered_length() {
    let rng = DcidRng::seeded(42);
    let replay = DcidRng::seeded(42);
    for shard_count in [1u32, 4, 24, 64] {
        for target in [0, shard_count / 2, shard_count - 1] {
            let plan = DcidPlan {
                len: REGISTERED_DCID_LEN,
                shard_count,
                target_slot: Some(target),
            };
            plan.validate().unwrap();
            for _ in 0..50 {
                let (dcid, attempts) = plan.draw(&rng);
                assert_eq!(dcid.len(), 20);
                // Independently replay the same stream until the first matching draw.
                let mut expected = [0; 20];
                let draws = (1..=4096)
                    .find(|_| {
                        replay.fill(&mut expected);
                        placement_slot(&expected, shard_count) == Some(target)
                    })
                    .expect("seeded stream reaches target");
                assert_eq!(attempts, draws);
                assert_eq!(dcid.as_slice(), expected.as_slice());
                assert_eq!(placement_slot(&dcid, shard_count), Some(target));
            }
        }
    }
}

#[test]
fn untargeted_draws_spread_uniformly_over_slots() {
    let rng = DcidRng::seeded(7);
    let plan = DcidPlan {
        len: REGISTERED_DCID_LEN,
        shard_count: 4,
        target_slot: None,
    };
    let mut counts = [0u32; 4];
    for _ in 0..40_000 {
        let (dcid, attempts) = plan.draw(&rng);
        assert_eq!(attempts, 1);
        counts[placement_slot(&dcid, 4).unwrap() as usize] += 1;
    }
    for count in counts {
        assert!((9_400..=10_600).contains(&count), "{counts:?}");
    }
}

#[test]
fn plan_validation_refuses_bad_shapes() {
    let ok = DcidPlan {
        len: 20,
        shard_count: 24,
        target_slot: Some(23),
    };
    assert!(ok.validate().is_ok());
    assert!(DcidPlan {
        target_slot: Some(24),
        ..ok
    }
    .validate()
    .is_err());
    assert!(DcidPlan {
        shard_count: 0,
        target_slot: None,
        ..ok
    }
    .validate()
    .is_err());
    assert!(DcidPlan {
        shard_count: 65,
        ..ok
    }
    .validate()
    .is_err());
    assert!(DcidPlan { len: 8, ..ok }.validate().is_ok());
    assert!(DcidPlan { len: 7, ..ok }.validate().is_err());
    assert!(DcidPlan { len: 21, ..ok }.validate().is_err());
    // The negative control's length is allowed, and is the one the
    // program does not hash-place.
    assert!(DcidPlan { len: 11, ..ok }.validate().is_ok());
}

#[tokio::test]
async fn provider_records_the_opening_dcid_only_inside_its_task_scope() {
    fn clock() -> u64 {
        1234
    }
    let plan = DcidPlan {
        len: 20,
        shard_count: 4,
        target_slot: Some(2),
    };
    let provider = provider(plan, Arc::new(DcidRng::seeded(1)), clock);
    let record = Arc::new(OpeningRecord::default());
    let cid = OPENING
        .scope(Arc::clone(&record), async { (provider)() })
        .await;
    let opening = record.take().expect("recorded");
    assert_eq!(&opening.dcid[..], &cid[..]);
    assert_eq!(opening.issued_ns, 1234);
    assert_eq!(placement_slot(&opening.dcid, 4), Some(2));
    // Outside any scope the provider still works and records nothing.
    let other = (provider)();
    assert_eq!(other.len(), 20);
    assert!(record.take().is_none());
}

#[test]
fn cohort_shares_are_exact_and_equal_the_global_index_rule() {
    for processes in 1..=6usize {
        for cohort in [0usize, 1, 3, 7, 1000, 1001, 8000, 40_000] {
            let shares: Vec<usize> = (0..processes)
                .map(|index| cohort_share(cohort, processes, index))
                .collect();
            assert_eq!(shares.iter().sum::<usize>(), cohort);
            for (index, share) in shares.iter().enumerate() {
                // #{local : local * processes + index < cohort}
                let by_global = (0..cohort + processes)
                    .filter(|local| local * processes + index < cohort)
                    .count();
                assert_eq!(*share, by_global, "p={processes} c={cohort} i={index}");
            }
        }
    }
    assert_eq!(cohort_share(10, 0, 0), 0);
    assert_eq!(cohort_share(10, 2, 2), 0);
}
