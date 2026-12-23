//! `wt_client_config`.

use super::{WT_CONGESTION_DEFAULT, congestion, given, wt_limits, wt_str};
use crate::fault::{Fault, init};
use crate::raw::{self, Out, export, flag};
use webtransport_core::client::{ClientConfig, ClientTimeouts, ClientTrust};

/// Trusts the certificate authorities of the operating system.
pub const WT_TRUST_PLATFORM: u32 = 0;
/// Trusts the authorities in `ca_pem` and those of the operating system.
pub const WT_TRUST_CA: u32 = 1;
/// Trusts the certificates whose SHA-256 is in `certificate_hashes` alone.
pub const WT_TRUST_PINNED: u32 = 2;
/// Trusts any certificate. For tests: it gives no protection at all.
pub const WT_TRUST_INSECURE: u32 = 3;

/// Whom a client trusts. A field that does not belong to `trust` must be
/// empty.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_client_trust {
    /// A `WT_TRUST_` value.
    pub trust: u32,
    pub reserved: u32,
    pub ca_pem: wt_str,
    /// 32 bytes for each of `certificate_hash_count` hashes.
    pub certificate_hashes: *const u8,
    pub certificate_hash_count: usize,
}

impl wt_client_trust {
    pub(crate) const PLATFORM: Self = Self {
        trust: WT_TRUST_PLATFORM,
        reserved: 0,
        ca_pem: wt_str::EMPTY,
        certificate_hashes: std::ptr::null(),
        certificate_hash_count: 0,
    };

    /// # Safety
    /// Its pointers are what the header says they are.
    pub(crate) unsafe fn to_core(self) -> Result<ClientTrust, Fault> {
        // SAFETY: the same contract.
        let ca = unsafe { self.ca_pem.some() }?;
        let hashes = self.certificate_hashes.cast::<[u8; 32]>();
        // SAFETY: the same contract; an array of bytes has no alignment.
        let pins = unsafe { raw::array(hashes, self.certificate_hash_count) }?;
        match (self.trust, ca, pins) {
            (WT_TRUST_PLATFORM, None, []) => Ok(ClientTrust::Platform),
            (WT_TRUST_INSECURE, None, []) => Ok(ClientTrust::Insecure),
            (WT_TRUST_CA, Some(pem), []) => Ok(ClientTrust::CaRoots(pem)),
            (WT_TRUST_PINNED, None, [_, ..]) => Ok(ClientTrust::Pinned(pins.to_vec())),
            (0..=WT_TRUST_INSECURE, ..) => Err(Fault::invalid(
                "trust needs its own field, and only that one, to be set",
            )),
            _ => Err(Fault::invalid("trust is not a WT_TRUST_ value")),
        }
    }
}

/// How a client connects.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_client_config {
    pub struct_size: u32,
    /// A `WT_CONGESTION_` value.
    pub congestion_control: u32,
    pub trust: wt_client_trust,
    /// The name to ask for and to check the certificate against, if it is not
    /// the one in the URL.
    pub server_name: wt_str,
    /// Null for the defaults. A client's idle timeout is 30 s and its
    /// keep-alive a third of it, unless set.
    pub limits: *const wt_limits,
    pub qpack_max_table_capacity: u64,
    /// The flags below are 0 or 1. This one may share a connection with
    /// another session of the engine that has the same settings.
    pub allow_pooling: u8,
    /// Fails the connect if the peer has no datagrams.
    pub require_unreliable: u8,
    /// Sends what it can before the handshake is done, if a ticket allows it.
    /// Such data can be replayed by an attacker.
    pub enable_0rtt: u8,
    /// Reports events to `wt_engine_read_log`.
    pub log: u8,
    /// Adds addresses and error details to those reports.
    pub debug: u8,
    pub reserved: [u8; 3],
}

impl wt_client_config {
    const DEFAULT: Self = Self {
        struct_size: size_of::<Self>() as u32,
        congestion_control: WT_CONGESTION_DEFAULT,
        trust: wt_client_trust::PLATFORM,
        server_name: wt_str::EMPTY,
        limits: std::ptr::null(),
        qpack_max_table_capacity: 0,
        allow_pooling: 0,
        require_unreliable: 0,
        enable_0rtt: 0,
        log: 0,
        debug: 0,
        reserved: [0; 3],
    };
}

pub(crate) struct ClientSetup {
    pub(crate) config: ClientConfig,
    pub(crate) log: bool,
    pub(crate) debug: bool,
}

impl ClientSetup {
    /// # Safety
    /// `from` is null or a `wt_client_config` whose pointers are what the
    /// header says they are.
    pub(crate) unsafe fn read(from: *const wt_client_config) -> Result<Self, Fault> {
        let own = if from.is_null() {
            wt_client_config::DEFAULT
        } else {
            // SAFETY: the same contract, and the struct starts with its size.
            unsafe { raw::config(from, wt_client_config::DEFAULT) }?
        };
        // SAFETY: the same contract.
        let limits = unsafe { wt_limits::read(own.limits) }?;
        let timeouts = ClientTimeouts::new(
            given(limits.handshake_timeout_ms),
            given(limits.idle_timeout_ms),
            given(limits.keep_alive_interval_ms),
        );
        let config = ClientConfig {
            limits: limits.to_core()?,
            timeouts,
            // SAFETY: the same contract.
            trust: unsafe { own.trust.to_core() }?,
            // SAFETY: the same contract.
            server_name: unsafe { own.server_name.some() }?,
            allow_pooling: flag(own.allow_pooling, "allow_pooling")?,
            require_unreliable: flag(own.require_unreliable, "require_unreliable")?,
            enable_0rtt: flag(own.enable_0rtt, "enable_0rtt")?,
            qpack_max_table_capacity: own
                .qpack_max_table_capacity
                .min(webtransport_core::client::MAX_QPACK_TABLE_CAPACITY),
            congestion_control: congestion(own.congestion_control)?,
        };
        config.validate()?;
        Ok(Self {
            config,
            log: flag(own.log, "log")?,
            debug: flag(own.debug, "debug")?,
        })
    }
}

export! {
    /// Fills in the defaults: the platform's trust, no pooling, no 0-RTT.
    fn wt_client_config_init(config: Out<'_, wt_client_config>) -> () {
        init(config, wt_client_config::DEFAULT);
    }
}
