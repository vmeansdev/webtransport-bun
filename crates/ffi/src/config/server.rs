//! `wt_server_config`.

use super::tls::{WT_UNKNOWN_SNI_UNSET, sni_certs, unknown_sni, wt_sni_cert};
use super::{WT_CONGESTION_DEFAULT, congestion, wt_limits, wt_rate_limits, wt_str};
use crate::fault::{Fault, init};
use crate::raw::{self, Out, export, flag};
use webtransport_core::quic_lb::QuicLbConfig;
use webtransport_core::reuseport_steering::ReusePortSteering;
use webtransport_core::server_config::ServerConfig;
use webtransport_core::server_spawn::{EarlyData, PortSharing};
use webtransport_core::server_tls::ResolverConfig;

/// Refuses 0-RTT data.
pub const WT_EARLY_DATA_OFF: u32 = 0;
/// Takes it, and shows a request once its handshake is confirmed.
pub const WT_EARLY_DATA_CONFIRMED: u32 = 1;
/// Takes it and shows the request at once. An attacker can replay it.
pub const WT_EARLY_DATA_IMMEDIATE: u32 = 2;

/// QUIC-LB connection ids, in plaintext, for a balancer that routes by them.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_quic_lb_config {
    pub struct_size: u32,
    pub nonce_len: u32,
    /// 0 to 6.
    pub config_rotation: u32,
    pub reserved: u32,
    pub server_id: *const u8,
    pub server_id_len: usize,
}

/// Routes packets among the sockets of a shared port by their QUIC-LB server
/// id, with BPF objects the operator pinned. Linux only.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_steering_config {
    pub struct_size: u32,
    /// The slot of this server in the socket array.
    pub key: u32,
    pub sock_array_pin_path: wt_str,
    /// Set by exactly one server of the group.
    pub attach_prog_pin_path: wt_str,
}

/// What a server is started with.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_server_config {
    pub struct_size: u32,
    /// A `WT_CONGESTION_` value.
    pub congestion_control: u32,
    /// The address to bind.
    pub host: wt_str,
    pub cert_pem: wt_str,
    pub key_pem: wt_str,
    pub sni_certs: *const wt_sni_cert,
    pub sni_cert_count: usize,
    /// A `WT_UNKNOWN_SNI_` value.
    pub unknown_sni: u32,
    /// A `WT_EARLY_DATA_` value.
    pub early_data: u32,
    /// Null for the defaults, like the pointers below.
    pub limits: *const wt_limits,
    pub rate_limits: *const wt_rate_limits,
    /// Null for ordinary connection ids.
    pub quic_lb: *const wt_quic_lb_config,
    /// Null for the kernel's own choice. Needs `reuse_port` and `quic_lb`.
    pub steering: *const wt_steering_config,
    pub qpack_max_table_capacity: u64,
    /// 0 lets the system choose; `wt_server_port` tells which.
    pub port: u16,
    /// The flags below are 0 or 1. This one makes a certificate up when none
    /// is given. For development: no client trusts it by itself.
    pub self_signed: u8,
    /// Shares the port with other servers that also set this. Refused on
    /// Windows; only Linux spreads connections over them.
    pub reuse_port: u8,
    /// Reports events to `wt_engine_read_log`.
    pub log: u8,
    /// Adds addresses and error details to those reports.
    pub debug: u8,
    pub reserved: [u8; 2],
}

impl wt_server_config {
    const DEFAULT: Self = Self {
        struct_size: size_of::<Self>() as u32,
        congestion_control: WT_CONGESTION_DEFAULT,
        host: wt_str::EMPTY,
        cert_pem: wt_str::EMPTY,
        key_pem: wt_str::EMPTY,
        sni_certs: std::ptr::null(),
        sni_cert_count: 0,
        unknown_sni: WT_UNKNOWN_SNI_UNSET,
        early_data: WT_EARLY_DATA_OFF,
        limits: std::ptr::null(),
        rate_limits: std::ptr::null(),
        quic_lb: std::ptr::null(),
        steering: std::ptr::null(),
        qpack_max_table_capacity: 0,
        port: 0,
        self_signed: 0,
        reuse_port: 0,
        log: 0,
        debug: 0,
        reserved: [0; 2],
    };

    /// # Safety
    /// Its pointers are what the header says they are.
    unsafe fn sharing(&self) -> Result<PortSharing, Fault> {
        let reuse_port = flag(self.reuse_port, "reuse_port")?;
        if self.steering.is_null() {
            return Ok(match reuse_port {
                true => PortSharing::ReusePort { steering: None },
                false => PortSharing::Exclusive,
            });
        }
        let nothing = wt_steering_config {
            struct_size: 0,
            key: 0,
            sock_array_pin_path: wt_str::EMPTY,
            attach_prog_pin_path: wt_str::EMPTY,
        };
        // SAFETY: the same contract, and the struct starts with its size.
        let own = unsafe { raw::config(self.steering, nothing) }?;
        let steering = ReusePortSteering {
            // SAFETY: the same contract.
            sock_array_pin_path: unsafe { own.sock_array_pin_path.text() }?,
            key: own.key,
            // SAFETY: the same contract.
            attach_prog_pin_path: unsafe { own.attach_prog_pin_path.some() }?,
        };
        if !reuse_port {
            steering.validate()?;
            return Err(Fault::invalid("steering needs reuse_port"));
        }
        let steering = Some(steering);
        Ok(PortSharing::ReusePort { steering })
    }

    /// # Safety
    /// Its pointers are what the header says they are.
    unsafe fn load_balancing(&self) -> Result<Option<QuicLbConfig>, Fault> {
        if self.quic_lb.is_null() {
            return Ok(None);
        }
        let nothing = wt_quic_lb_config {
            struct_size: 0,
            nonce_len: 0,
            config_rotation: 0,
            reserved: 0,
            server_id: std::ptr::null(),
            server_id_len: 0,
        };
        // SAFETY: the same contract, and the struct starts with its size.
        let own = unsafe { raw::config(self.quic_lb, nothing) }?;
        // SAFETY: the same contract.
        let server_id = unsafe { raw::bytes(own.server_id, own.server_id_len) }?;
        let rotation = u8::try_from(own.config_rotation)
            .map_err(|_| Fault::invalid("quic_lb.config_rotation must be from 0 to 6"))?;
        QuicLbConfig::new(server_id.to_vec(), own.nonce_len as usize, rotation)
            .map(Some)
            .map_err(|e| Fault::invalid(e.to_string()))
    }
}

pub(crate) struct ServerSetup {
    pub(crate) config: ServerConfig,
    pub(crate) log: bool,
}

impl ServerSetup {
    /// # Safety
    /// `from` is a `wt_server_config` whose pointers are what the header says
    /// they are.
    pub(crate) unsafe fn read(from: *const wt_server_config) -> Result<Self, Fault> {
        // SAFETY: the same contract, and the struct starts with its size.
        let own = unsafe { raw::config(from, wt_server_config::DEFAULT) }?;
        let tls = ResolverConfig {
            // SAFETY: the same contract.
            default_cert_pem: unsafe { own.cert_pem.text() }?,
            // SAFETY: the same contract.
            default_key_pem: unsafe { own.key_pem.text() }?,
            self_signed: flag(own.self_signed, "self_signed")?,
            // SAFETY: the same contract.
            sni_certs: unsafe { sni_certs(own.sni_certs, own.sni_cert_count) }?,
            unknown_sni_policy: unknown_sni(own.unknown_sni)?,
        };
        // SAFETY: the same contract.
        let host = unsafe { own.host.text() }?;
        let config = ServerConfig {
            // SAFETY: the same contract.
            limits: unsafe { wt_limits::read(own.limits) }?.to_core()?,
            // SAFETY: the same contract.
            rate_limits: unsafe { wt_rate_limits::read(own.rate_limits) }?,
            congestion_control: congestion(own.congestion_control)?,
            early_data: match own.early_data {
                WT_EARLY_DATA_OFF => EarlyData::Off,
                WT_EARLY_DATA_CONFIRMED => EarlyData::ZeroRtt,
                WT_EARLY_DATA_IMMEDIATE => EarlyData::ZeroRttEarlySession,
                _ => return Err(Fault::invalid("early_data is not a WT_EARLY_DATA_ value")),
            },
            qpack_max_table_capacity: own
                .qpack_max_table_capacity
                .min(webtransport_core::client::MAX_QPACK_TABLE_CAPACITY),
            // SAFETY: the same contract.
            sharing: unsafe { own.sharing() }?,
            // SAFETY: the same contract.
            quic_lb: unsafe { own.load_balancing() }?,
            debug: flag(own.debug, "debug")?,
            ..ServerConfig::new(host, own.port, tls)
        };
        config.validate()?;
        let log = flag(own.log, "log")?;
        Ok(Self { config, log })
    }
}

export! {
    /// Fills in the defaults. `host` and a certificate are still needed.
    fn wt_server_config_init(config: Out<'_, wt_server_config>) -> () {
        init(config, wt_server_config::DEFAULT);
    }
}
