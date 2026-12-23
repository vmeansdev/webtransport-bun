#![expect(
    unsafe_code,
    reason = "tests call the module bpf(2) helper directly with their own attribute structs"
)]
use super::*;

#[test]
fn update_on_non_map_returns_an_os_error_before_fd_conversion() {
    let file = std::fs::File::open("/dev/null").unwrap();
    let key = 1u32;
    let value = 2u64;
    let mut attr = BpfMapUpdateAttr {
        map_fd: file.as_raw_fd() as u32,
        _pad: 0,
        key: &key as *const u32 as u64,
        value: &value as *const u64 as u64,
        flags: BPF_NOEXIST,
    };
    // SAFETY: the command's own attribute, with live key and value.
    let err = unsafe { bpf_call(BPF_MAP_UPDATE_ELEM, &mut attr) }.unwrap_err();
    assert!(err.raw_os_error().is_some());
}

#[test]
fn attach_rejects_an_open_file_that_is_not_a_steering_program() {
    let socket =
        crate::server_spawn::bind_reuse_port_socket("127.0.0.1:0".parse().unwrap()).unwrap();
    let steering = super::super::ReusePortSteering {
        sock_array_pin_path: "/mock/map".into(),
        key: 0,
        attach_prog_pin_path: Some("/mock/program".into()),
    };
    SUBSTITUTE_PIN_FDS.set(true);
    let result = install(&socket, &steering);
    SUBSTITUTE_PIN_FDS.set(false);
    let err = result.unwrap_err();
    assert!(
        err.contains("failed to attach steering program '/mock/program'"),
        "{err}"
    );
}

#[test]
fn only_a_reuseport_sockarray_the_key_and_value_fit_is_steerable() {
    let sockarray = |key_size, value_size| MapShape {
        map_type: BPF_MAP_TYPE_REUSEPORT_SOCKARRAY,
        id: 7,
        key_size,
        value_size,
    };
    for accepted in [sockarray(4, 8), sockarray(4, 4)] {
        assert!(accepted.is_steerable(), "{accepted:?}");
    }
    let hash = MapShape {
        map_type: 1,
        ..sockarray(4, 8)
    };
    for refused in [
        hash,
        sockarray(8, 8),
        sockarray(0, 8),
        sockarray(4, 16),
        MapShape::default(),
    ] {
        assert!(!refused.is_steerable(), "{refused:?}");
    }
}

#[test]
fn a_pin_of_the_wrong_shape_fails_before_any_insert() {
    let socket =
        crate::server_spawn::bind_reuse_port_socket("127.0.0.1:0".parse().unwrap()).unwrap();
    let steering = super::super::ReusePortSteering {
        sock_array_pin_path: "/mock/slot_by_server_id".into(),
        key: 0,
        attach_prog_pin_path: None,
    };
    let sockarray = SUBSTITUTE_MAP_SHAPE.get();
    SUBSTITUTE_PIN_FDS.set(true);
    SUBSTITUTE_UPDATES.set(0);
    let accepted = install(&socket, &steering);
    let updates_after_sockarray = SUBSTITUTE_UPDATES.get();
    SUBSTITUTE_MAP_SHAPE.set(MapShape {
        map_type: 1,
        key_size: 20,
        ..sockarray
    });
    let refused = install(&socket, &steering);
    let updates_after_hash = SUBSTITUTE_UPDATES.get();
    SUBSTITUTE_MAP_SHAPE.set(sockarray);
    SUBSTITUTE_PIN_FDS.set(false);

    accepted.unwrap();
    assert_eq!(updates_after_sockarray, 1, "a sockarray gets the socket");
    let err = refused.unwrap_err();
    assert!(
        err.contains("'/mock/slot_by_server_id' is not a usable map: type 1, 20-byte key"),
        "{err}"
    );
    assert_eq!(updates_after_hash, 1, "a refused map is never written");
}
