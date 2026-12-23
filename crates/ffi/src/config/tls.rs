//! A server's certificates, at its start and while it runs.

use super::wt_str;
use crate::fault::{Fault, init};
use crate::raw::{self, Out, export, flag};
use webtransport_core::server_tls::{SniCertConfig, TlsUpdate, UnknownSniPolicy};

/// Not set: refuse when there are SNI certificates.
pub const WT_UNKNOWN_SNI_UNSET: u32 = 0;
/// Refuses a handshake for a name no certificate is for.
pub const WT_UNKNOWN_SNI_REJECT: u32 = 1;
/// Answers it with the default certificate.
pub const WT_UNKNOWN_SNI_DEFAULT: u32 = 2;

pub(super) fn unknown_sni(value: u32) -> Result<Option<UnknownSniPolicy>, Fault> {
    match value {
        WT_UNKNOWN_SNI_UNSET => Ok(None),
        WT_UNKNOWN_SNI_REJECT => Ok(Some(UnknownSniPolicy::Reject)),
        WT_UNKNOWN_SNI_DEFAULT => Ok(Some(UnknownSniPolicy::Default)),
        _ => Err(Fault::invalid("unknown_sni is not a WT_UNKNOWN_SNI_ value")),
    }
}

/// The certificate for one host name.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_sni_cert {
    pub server_name: wt_str,
    pub cert_pem: wt_str,
    pub key_pem: wt_str,
}

/// # Safety
/// `certs` has `count` entries whose strings are what the header says.
pub(super) unsafe fn sni_certs(
    certs: *const wt_sni_cert,
    count: usize,
) -> Result<Vec<SniCertConfig>, Fault> {
    // SAFETY: the same contract.
    let certs = unsafe { raw::array(certs, count) }?;
    let read = |cert: &wt_sni_cert| {
        Ok(SniCertConfig {
            // SAFETY: the same contract.
            server_name: unsafe { cert.server_name.text() }?,
            // SAFETY: the same contract.
            cert_pem: unsafe { cert.cert_pem.text() }?,
            // SAFETY: the same contract.
            key_pem: unsafe { cert.key_pem.text() }?,
        })
    };
    certs.iter().map(read).collect()
}

/// A change of a running server's certificates, made as a whole or not at
/// all. What is not set stays.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_tls_update {
    pub struct_size: u32,
    /// A `WT_UNKNOWN_SNI_` value.
    pub unknown_sni: u32,
    /// The new default certificate and key; both or neither.
    pub cert_pem: wt_str,
    pub key_pem: wt_str,
    /// Certificates to add, or to put in place of those with the same name.
    pub sni_certs: *const wt_sni_cert,
    pub sni_cert_count: usize,
    /// Names to remove. Not together with `replace_sni`.
    pub remove_names: *const wt_str,
    pub remove_name_count: usize,
    /// 1 drops every SNI certificate that is not in `sni_certs`.
    pub replace_sni: u8,
    pub reserved: [u8; 7],
}

impl wt_tls_update {
    const DEFAULT: Self = Self {
        struct_size: size_of::<Self>() as u32,
        unknown_sni: WT_UNKNOWN_SNI_UNSET,
        cert_pem: wt_str::EMPTY,
        key_pem: wt_str::EMPTY,
        sni_certs: std::ptr::null(),
        sni_cert_count: 0,
        remove_names: std::ptr::null(),
        remove_name_count: 0,
        replace_sni: 0,
        reserved: [0; 7],
    };

    /// # Safety
    /// `from` is a `wt_tls_update` whose pointers are what the header says
    /// they are.
    pub(crate) unsafe fn read(from: *const Self) -> Result<TlsUpdate, Fault> {
        // SAFETY: the same contract, and the struct starts with its size.
        let own = unsafe { raw::config(from, Self::DEFAULT) }?;
        // SAFETY: the same contract.
        let certs = unsafe { sni_certs(own.sni_certs, own.sni_cert_count) }?;
        // SAFETY: the same contract.
        let names = unsafe { raw::array(own.remove_names, own.remove_name_count) }?;
        let names = names
            .iter()
            // SAFETY: the same contract.
            .map(|name| unsafe { name.text() })
            .collect::<Result<Vec<_>, _>>()?;
        let replace = flag(own.replace_sni, "replace_sni")?;
        if replace && !names.is_empty() {
            return Err(Fault::invalid(
                "remove_names and replace_sni exclude each other",
            ));
        }
        let some = !certs.is_empty();
        let (sni, sni_upsert) = match replace {
            true => (Some(certs), None),
            false => (None, some.then_some(certs)),
        };
        Ok(TlsUpdate {
            // SAFETY: the same contract.
            cert_pem: unsafe { own.cert_pem.some() }?,
            // SAFETY: the same contract.
            key_pem: unsafe { own.key_pem.some() }?,
            sni,
            sni_upsert,
            sni_remove: Some(names).filter(|names| !names.is_empty()),
            unknown_sni_policy: unknown_sni(own.unknown_sni)?,
        })
    }
}

export! {
    /// Fills in an update that changes nothing.
    fn wt_tls_update_init(update: Out<'_, wt_tls_update>) -> () {
        init(update, wt_tls_update::DEFAULT);
    }
}
