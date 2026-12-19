use super::*;

fn parse(json: &str) -> Result<Option<ReusePortSteering>, String> {
    parse_steering_options(&serde_json::from_str(json).expect("test json"))
}

#[test]
fn absent_option_parses_to_none() {
    assert_eq!(parse("{}"), Ok(None));
}

#[test]
fn full_option_parses() {
    let parsed = parse(
        r#"{"reusePortSteering": {"sockArrayPinPath": "/sys/fs/bpf/g6/socks",
            "key": 3, "attachProgPinPath": "/sys/fs/bpf/g6/steer"}}"#,
    )
    .expect("valid option")
    .expect("present");
    assert_eq!(parsed.key, 3);
    assert_eq!(parsed.sock_array_pin_path, "/sys/fs/bpf/g6/socks");
    assert_eq!(
        parsed.attach_prog_pin_path.as_deref(),
        Some("/sys/fs/bpf/g6/steer")
    );
}

#[test]
fn shape_errors_are_specific() {
    assert!(
        parse(r#"{"reusePortSteering": 7}"#)
            .unwrap_err()
            .contains("must be an object")
    );
    assert!(
        parse(r#"{"reusePortSteering": {"key": 0}}"#)
            .unwrap_err()
            .contains("sockArrayPinPath"),
        "missing map pin must be named"
    );
    assert!(
        parse(r#"{"reusePortSteering": {"sockArrayPinPath": "rel/path", "key": 0}}"#)
            .unwrap_err()
            .contains("absolute")
    );
    assert!(
        parse(r#"{"reusePortSteering": {"sockArrayPinPath": "/p", "key": -1}}"#)
            .unwrap_err()
            .contains("non-negative")
    );
    assert!(
        parse(r#"{"reusePortSteering": {"sockArrayPinPath": "/p", "key": 0, "extra": 1}}"#)
            .unwrap_err()
            .contains("unknown field 'extra'")
    );
}

#[cfg(not(target_os = "linux"))]
#[test]
fn install_refuses_off_linux() {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").expect("socket");
    let steering = ReusePortSteering {
        sock_array_pin_path: "/sys/fs/bpf/never".to_string(),
        key: 0,
        attach_prog_pin_path: None,
    };
    assert_eq!(
        install(&socket, &steering),
        Err(STEERING_UNSUPPORTED.to_string())
    );
}

/// Live kernel-facing test, gated: needs CAP_BPF and a Linux kernel, so it
/// runs on the bench rig (`WEBTRANSPORT_TEST_BPF=1 sudo -E cargo test`),
/// not in ordinary CI. It exercises the full path: create + pin a real
/// REUSEPORT_SOCKARRAY, insert a bound reusePort socket, verify NOEXIST
/// refuses a duplicate slot, and verify a wrong-type pin is refused.
#[cfg(target_os = "linux")]
#[test]
#[expect(
    unsafe_code,
    reason = "the test creates and pins a real sockarray through raw bpf(2) calls"
)]
fn live_sockarray_insert_and_noexist_refusal() {
    if std::env::var("WEBTRANSPORT_TEST_BPF").as_deref() != Ok("1") {
        eprintln!("skipping live BPF test (set WEBTRANSPORT_TEST_BPF=1 on a rig with CAP_BPF)");
        return;
    }

    #[repr(C)]
    struct BpfMapCreateAttr {
        map_type: u32,
        key_size: u32,
        value_size: u32,
        max_entries: u32,
        map_flags: u32,
    }
    #[repr(C)]
    struct BpfObjPinAttr {
        pathname: u64,
        bpf_fd: u32,
        file_flags: u32,
    }
    const BPF_MAP_CREATE: libc::c_int = 0;
    const BPF_OBJ_PIN: libc::c_int = 6;
    const BPF_MAP_TYPE_REUSEPORT_SOCKARRAY: u32 = 20;

    let mut create = BpfMapCreateAttr {
        map_type: BPF_MAP_TYPE_REUSEPORT_SOCKARRAY,
        key_size: 4,
        value_size: 8,
        max_entries: 4,
        map_flags: 0,
    };
    // SAFETY: `create` is a live, fully initialised attr of the size passed.
    let map_fd = unsafe {
        libc::syscall(
            libc::SYS_bpf,
            BPF_MAP_CREATE,
            &mut create as *mut _ as *mut libc::c_void,
            std::mem::size_of::<BpfMapCreateAttr>() as u32,
        )
    };
    assert!(
        map_fd >= 0,
        "map create failed: {}",
        std::io::Error::last_os_error()
    );

    let pin_dir = format!("/sys/fs/bpf/wtb-steering-test-{}", std::process::id());
    std::fs::create_dir_all(&pin_dir).expect("bpffs dir");
    let pin_path = format!("{pin_dir}/socks");
    let c_path = std::ffi::CString::new(pin_path.clone()).expect("path");
    let mut pin = BpfObjPinAttr {
        pathname: c_path.as_ptr() as u64,
        bpf_fd: map_fd as u32,
        file_flags: 0,
    };
    // SAFETY: `pin` is a live, fully initialised attr of the size passed, and
    // `c_path` outlives the call.
    let pinned = unsafe {
        libc::syscall(
            libc::SYS_bpf,
            BPF_OBJ_PIN,
            &mut pin as *mut _ as *mut libc::c_void,
            std::mem::size_of::<BpfObjPinAttr>() as u32,
        )
    };
    assert!(
        pinned >= 0,
        "pin failed: {}",
        std::io::Error::last_os_error()
    );

    let socket = crate::server_spawn::bind_reuse_port_socket("127.0.0.1:0".parse().expect("addr"))
        .expect("reusePort socket");
    let steering = ReusePortSteering {
        sock_array_pin_path: pin_path.clone(),
        key: 1,
        attach_prog_pin_path: None,
    };
    install(&socket, &steering).expect("first insert lands");

    // Same slot again from a second live socket: BPF_NOEXIST must refuse
    // with the sibling-eviction message, not silently replace.
    let second = crate::server_spawn::bind_reuse_port_socket(socket.local_addr().expect("addr"))
        .expect("second reusePort socket");
    let err = install(&second, &steering).expect_err("duplicate slot must refuse");
    assert!(err.contains("already occupied"), "unexpected error: {err}");

    // A pin that is not a sockarray must be refused by the kernel, and the
    // error must name the path.
    let bogus = ReusePortSteering {
        sock_array_pin_path: format!("{pin_dir}/missing"),
        key: 0,
        attach_prog_pin_path: None,
    };
    let err = install(&socket, &bogus).expect_err("missing pin must refuse");
    assert!(err.contains("not found"), "unexpected error: {err}");

    drop(socket);
    drop(second);
    // SAFETY: the test owns `map_fd` and closes it once.
    unsafe { libc::close(map_fd as libc::c_int) };
    let _ = std::fs::remove_file(&pin_path);
    let _ = std::fs::remove_dir(&pin_dir);
}

#[cfg(target_os = "linux")]
#[test]
fn nonexistent_sockarray_pin_reports_the_failed_stage() {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let steering = ReusePortSteering {
        sock_array_pin_path: "/dev/null/not-a-pin".into(),
        key: 0,
        attach_prog_pin_path: None,
    };
    let error = install(&socket, &steering).unwrap_err();
    assert!(error.contains("steering sockarray pin"), "{error}");
    assert!(error.contains(&steering.sock_array_pin_path), "{error}");
}
