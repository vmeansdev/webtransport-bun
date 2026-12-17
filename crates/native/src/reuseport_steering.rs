//! CID-steered SO_REUSEPORT groups: insert this instance's bound socket into a
//! pinned `BPF_MAP_TYPE_REUSEPORT_SOCKARRAY` and optionally attach the pinned
//! `sk_reuseport` program to the group.
//!
//! This is the third deployment hook (after `reusePort` and `quicLb`): the
//! socket fd never leaves the addon, so without this nothing can wire the
//! kernel's CID steering to it (examples/quic-lb/README.md documents the gap).
//! Everything here is fail-closed on purpose — a steering misconfiguration
//! must fail server startup, never silently fall back to 4-tuple hashing,
//! because a hash-steered group looks healthy while measuring (or serving)
//! the wrong deployment.
//!
//! Kernel semantics this leans on (verified against the bench rig):
//! - the sockarray entry is auto-removed when the socket closes, so rebind
//!   after close needs no explicit delete (a fast close→rebind can race the
//!   removal and see `EEXIST`; callers treat that like `AddrInUse`);
//! - `SO_ATTACH_REUSEPORT_EBPF` stores the program on the *group*, covering
//!   sockets that join later and surviving the attaching socket's death while
//!   any member lives;
//! - attach/insert ordering is therefore free: a lookup miss in the program
//!   falls back to `SK_PASS` (kernel hash) until the slot is populated.

/// One instance's steering wiring, resolved at bind time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReusePortSteering {
    /// Pinned `BPF_MAP_TYPE_REUSEPORT_SOCKARRAY` (bpffs path).
    pub sock_array_pin_path: String,
    /// This instance's slot — by convention equal to the numeric QUIC-LB
    /// server id, and the same value the steering program's
    /// `slot_by_server_id` map resolves to.
    pub key: u32,
    /// Pinned `sk_reuseport` program to attach to the group. Exactly one
    /// instance per group passes this.
    pub attach_prog_pin_path: Option<String>,
}

/// Rejection message for `reusePortSteering` on non-Linux builds.
pub(crate) const STEERING_UNSUPPORTED: &str =
    "reusePortSteering requires Linux (BPF reuseport sockarrays); \
     this platform does not provide them";

pub(crate) const fn steering_supported() -> bool {
    cfg!(target_os = "linux")
}

#[cfg(target_os = "linux")]
mod imp {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

    // bpf(2) command numbers and flags (include/uapi/linux/bpf.h; stable ABI).
    const BPF_MAP_UPDATE_ELEM: libc::c_int = 2;
    const BPF_OBJ_GET: libc::c_int = 7;
    const BPF_OBJ_GET_INFO_BY_FD: libc::c_int = 15;
    const BPF_NOEXIST: u64 = 1;
    const BPF_MAP_TYPE_REUSEPORT_SOCKARRAY: u32 = 20;
    // asm-generic/socket.h; identical across Linux architectures in use here.
    const SO_ATTACH_REUSEPORT_EBPF: libc::c_int = 52;

    #[repr(C)]
    struct BpfObjGetAttr {
        pathname: u64,
        bpf_fd: u32,
        file_flags: u32,
    }

    #[repr(C)]
    struct BpfMapUpdateAttr {
        map_fd: u32,
        _pad: u32,
        key: u64,
        value: u64,
        flags: u64,
    }

    #[repr(C)]
    struct BpfObjInfoAttr {
        bpf_fd: u32,
        info_len: u32,
        info: u64,
    }

    /// The head of the kernel's `bpf_map_info`, which only ever grows at its end.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    struct MapShape {
        map_type: u32,
        id: u32,
        key_size: u32,
        value_size: u32,
    }

    impl MapShape {
        /// An update makes the kernel read `key_size` and `value_size` bytes
        /// from our `u32` key and `u64` value, so the map must not ask for more.
        fn is_steerable(self) -> bool {
            self.map_type == BPF_MAP_TYPE_REUSEPORT_SOCKARRAY
                && self.key_size == 4
                && matches!(self.value_size, 4 | 8)
        }
    }

    #[cfg(test)]
    thread_local! {
        static SUBSTITUTE_PIN_FDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static SUBSTITUTE_MAP_SHAPE: std::cell::Cell<MapShape> = const {
            std::cell::Cell::new(MapShape {
                map_type: BPF_MAP_TYPE_REUSEPORT_SOCKARRAY,
                id: 1,
                key_size: 4,
                value_size: 8,
            })
        };
        static SUBSTITUTE_UPDATES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    #[cfg(test)]
    mod tests;

    /// # Safety
    /// `T` must be the `repr(C)` attribute struct of `cmd`, and every address in
    /// it must point at live memory of the size the kernel uses for that command.
    unsafe fn bpf_call<T>(cmd: libc::c_int, attr: &mut T) -> std::io::Result<RawFd> {
        // Substitute only pin lookup and insertion. Each OBJ_GET hands off
        // a fresh owned descriptor, leaving the real setsockopt to reject it.
        #[cfg(test)]
        if SUBSTITUTE_PIN_FDS.get() {
            use std::os::fd::IntoRawFd;
            return match cmd {
                BPF_OBJ_GET => Ok(std::fs::File::open("/dev/null")?.into_raw_fd()),
                BPF_MAP_UPDATE_ELEM => {
                    SUBSTITUTE_UPDATES.set(SUBSTITUTE_UPDATES.get() + 1);
                    Ok(0)
                }
                _ => unreachable!(),
            };
        }
        // SAFETY: the caller supplied this command's attribute struct, and the
        // kernel reads exactly `size` bytes of it.
        let ret = unsafe {
            libc::syscall(
                libc::SYS_bpf,
                cmd,
                attr as *mut T as *mut libc::c_void,
                std::mem::size_of::<T>() as u32,
            )
        };
        if ret < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(ret as RawFd)
        }
    }

    fn obj_get(pin_path: &str, what: &str) -> Result<OwnedFd, String> {
        let path = std::ffi::CString::new(pin_path)
            .map_err(|_| format!("steering {what} pin path contains a NUL byte"))?;
        let mut attr = BpfObjGetAttr {
            pathname: path.as_ptr() as u64,
            bpf_fd: 0,
            file_flags: 0,
        };
        // SAFETY: the command's own attribute; `path` is a live C string.
        match unsafe { bpf_call(BPF_OBJ_GET, &mut attr) } {
            // SAFETY: a successful BPF_OBJ_GET returns a fresh fd we own.
            Ok(fd) => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
            Err(e) => Err(match e.raw_os_error() {
                Some(libc::ENOENT) => format!(
                    "steering {what} pin not found at '{pin_path}' — \
                     run the steering setup (bpftool loadall/pinmaps) first"
                ),
                Some(libc::EPERM) | Some(libc::EACCES) => format!(
                    "opening steering {what} pin '{pin_path}' requires CAP_BPF \
                     (or root): {e}"
                ),
                _ => format!("failed to open steering {what} pin '{pin_path}': {e}"),
            }),
        }
    }

    fn map_shape(map: &OwnedFd) -> std::io::Result<MapShape> {
        #[cfg(test)]
        if SUBSTITUTE_PIN_FDS.get() {
            return Ok(SUBSTITUTE_MAP_SHAPE.get());
        }
        let mut shape = MapShape::default();
        let mut attr = BpfObjInfoAttr {
            bpf_fd: map.as_raw_fd() as u32,
            info_len: std::mem::size_of::<MapShape>() as u32,
            info: &raw mut shape as u64,
        };
        // SAFETY: the command's own attribute; the kernel writes at most
        // `info_len` bytes, which is the size of `shape`.
        unsafe { bpf_call(BPF_OBJ_GET_INFO_BY_FD, &mut attr) }?;
        Ok(shape)
    }

    pub(super) fn install(
        socket: &std::net::UdpSocket,
        steering: &super::ReusePortSteering,
    ) -> Result<(), String> {
        let map_fd = obj_get(&steering.sock_array_pin_path, "sockarray")?;
        let shape = map_shape(&map_fd).map_err(|e| {
            format!(
                "failed to inspect steering sockarray pin '{}': {e}",
                steering.sock_array_pin_path
            )
        })?;
        if !shape.is_steerable() {
            return Err(format!(
                "steering sockarray pin '{}' is not a usable map: type {}, {}-byte key, \
                 {}-byte value (is the pin a BPF_MAP_TYPE_REUSEPORT_SOCKARRAY?)",
                steering.sock_array_pin_path, shape.map_type, shape.key_size, shape.value_size
            ));
        }
        let key: u32 = steering.key;
        let value: u64 = socket.as_raw_fd() as u64;
        let mut attr = BpfMapUpdateAttr {
            map_fd: map_fd.as_raw_fd() as u32,
            _pad: 0,
            key: &key as *const u32 as u64,
            value: &value as *const u64 as u64,
            // NOEXIST, never ANY: ANY would let a mis-keyed instance silently
            // evict a live sibling from its slot, degrading that sibling's
            // flows to hash fallback with no error anywhere.
            flags: BPF_NOEXIST,
        };
        // SAFETY: the command's own attribute; `is_steerable` bounded the sizes
        // the kernel reads by those of `key` and `value`, live until it returns.
        unsafe { bpf_call(BPF_MAP_UPDATE_ELEM, &mut attr) }.map_err(|e| {
            match e.raw_os_error() {
                Some(libc::EEXIST) => format!(
                    "steering slot {key} is already occupied in '{}' — another \
                 instance holds it, or a just-closed socket's removal is still \
                 in flight (retryable, like AddrInUse)",
                    steering.sock_array_pin_path
                ),
                Some(libc::E2BIG) => format!(
                    "steering slot {key} is out of range for '{}'",
                    steering.sock_array_pin_path
                ),
                _ => format!(
                    "failed to insert socket into steering slot {key} of '{}': {e} \
                 (is the pin a BPF_MAP_TYPE_REUSEPORT_SOCKARRAY?)",
                    steering.sock_array_pin_path
                ),
            }
        })?;

        if let Some(prog_pin) = &steering.attach_prog_pin_path {
            let prog_fd = obj_get(prog_pin, "program")?;
            let prog_raw: libc::c_int = prog_fd.as_raw_fd();
            // SAFETY: the option value is a live int of the declared size.
            let ret = unsafe {
                libc::setsockopt(
                    socket.as_raw_fd(),
                    libc::SOL_SOCKET,
                    SO_ATTACH_REUSEPORT_EBPF,
                    &prog_raw as *const libc::c_int as *const libc::c_void,
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                )
            };
            if ret != 0 {
                let e = std::io::Error::last_os_error();
                return Err(format!(
                    "failed to attach steering program '{prog_pin}' to the \
                     reuseport group: {e} (is the pin an sk_reuseport program?)"
                ));
            }
        }
        Ok(())
    }
}

/// Wires one bound `SO_REUSEPORT` socket into the steering group: inserts it
/// at `key` in the pinned sockarray (`BPF_NOEXIST`) and, when
/// `attach_prog_pin_path` is set, attaches the pinned program to the group.
#[cfg(target_os = "linux")]
pub(crate) fn install(
    socket: &std::net::UdpSocket,
    steering: &ReusePortSteering,
) -> Result<(), String> {
    imp::install(socket, steering)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn install(
    _socket: &std::net::UdpSocket,
    _steering: &ReusePortSteering,
) -> Result<(), String> {
    Err(STEERING_UNSUPPORTED.to_string())
}

/// Parses the `reusePortSteering` option object. `Ok(None)` when absent.
/// Shape errors here; the platform/reusePort/quicLb cross-checks live at the
/// napi layer beside the other bind-option refusals.
pub(crate) fn parse_steering_options(
    opts: &serde_json::Value,
) -> Result<Option<ReusePortSteering>, String> {
    let Some(value) = opts.get("reusePortSteering") else {
        return Ok(None);
    };
    let Some(obj) = value.as_object() else {
        return Err("reusePortSteering must be an object".to_string());
    };
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "sockArrayPinPath" | "key" | "attachProgPinPath"
        ) {
            return Err(format!("reusePortSteering has unknown field '{key}'"));
        }
    }
    let sock_array_pin_path = obj
        .get("sockArrayPinPath")
        .and_then(|v| v.as_str())
        .ok_or("reusePortSteering.sockArrayPinPath must be a string")?;
    if !sock_array_pin_path.starts_with('/') {
        return Err(
            "reusePortSteering.sockArrayPinPath must be an absolute bpffs path".to_string(),
        );
    }
    let key = obj
        .get("key")
        .and_then(|v| v.as_u64())
        .ok_or("reusePortSteering.key must be a non-negative integer")?;
    if key > u32::MAX as u64 {
        return Err("reusePortSteering.key must fit in 32 bits".to_string());
    }
    let attach_prog_pin_path = match obj.get("attachProgPinPath") {
        None => None,
        Some(v) => {
            let path = v
                .as_str()
                .ok_or("reusePortSteering.attachProgPinPath must be a string")?;
            if !path.starts_with('/') {
                return Err(
                    "reusePortSteering.attachProgPinPath must be an absolute bpffs path"
                        .to_string(),
                );
            }
            Some(path.to_string())
        }
    };
    Ok(Some(ReusePortSteering {
        sock_array_pin_path: sock_array_pin_path.to_string(),
        key: key as u32,
        attach_prog_pin_path,
    }))
}

#[cfg(test)]
#[path = "reuseport_steering_tests.rs"]
mod tests;
