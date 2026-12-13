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
    let err = bpf_call(BPF_MAP_UPDATE_ELEM, &mut attr).unwrap_err();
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
