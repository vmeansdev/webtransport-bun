//! `wt_client_trust`.

use super::wt_str;
use crate::fault::{Fault, init};
use crate::raw::{self, Out, export};
use webtransport_core::client::ClientTrust;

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
    pub struct_size: u32,
    /// A `WT_TRUST_` value.
    pub trust: u32,
    pub ca_pem: wt_str,
    /// 32 bytes for each of `certificate_hash_count` hashes.
    pub certificate_hashes: *const u8,
    pub certificate_hash_count: usize,
}

impl wt_client_trust {
    const PLATFORM: Self = Self {
        struct_size: size_of::<Self>() as u32,
        trust: WT_TRUST_PLATFORM,
        ca_pem: wt_str::EMPTY,
        certificate_hashes: std::ptr::null(),
        certificate_hash_count: 0,
    };

    /// The platform's authorities if `from` is null.
    ///
    /// # Safety
    /// `from` and its pointers are what the header says they are.
    pub(crate) unsafe fn read(from: *const Self) -> Result<ClientTrust, Fault> {
        if from.is_null() {
            return Ok(ClientTrust::Platform);
        }
        // SAFETY: the same contract, and the struct starts with its size.
        let own = unsafe { raw::config(from, Self::PLATFORM) }?;
        // SAFETY: the same contract.
        let ca = unsafe { own.ca_pem.some() }?;
        let hashes = own.certificate_hashes.cast::<[u8; 32]>();
        // SAFETY: the same contract; an array of bytes has no alignment.
        let pins = unsafe { raw::array(hashes, own.certificate_hash_count) }?;
        match (own.trust, ca, pins) {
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

export! {
    /// Fills in the defaults: `WT_TRUST_PLATFORM`.
    fn wt_client_trust_init(trust: Out<'_, wt_client_trust>) -> () {
        init(trust, wt_client_trust::PLATFORM);
    }
}
