//! QUIC-LB connection IDs: a cleartext server ID an L4 balancer can read.
//!
//! Written against **draft-ietf-quic-load-balancers-21** (August 2025, expires
//! 28 February 2026), the current revision at the time of writing. Every
//! section reference below is to that revision.
//!
//! This implements the **keyless configuration**: §5.3 makes the 16-octet key
//! optional, and §5.4 says that with no key the server writes the first octet
//! and its server ID into their fields and the connection ID is complete. A
//! keyed configuration is the same CID format with the plaintext block
//! encrypted; it is a later option, not a different scheme.
//!
//! Layout (§5.2 Figure 2, §3.4 Figure 1):
//!
//! ```text
//! QUIC-LB Connection ID {
//!     First Octet {
//!         Config Rotation (3),        // §3.1: MUST NOT be 0b111
//!         CID Len or Random Bits (5), // §3.3: random here (see below)
//!     },
//!     Plaintext Block {
//!         Server ID (8..),            // §5.3: >= 1 octet
//!         Nonce (32..),               // §5.3: >= 4 octets
//!     },
//! }
//! ```
//!
//! The five low bits of the first octet carry length self-description only for
//! hardware crypto offload, which §3.3 calls "a function of particular server
//! devices and is irrelevant to load balancers". We do not use it, so we follow
//! the same section's guidance for that case: choose those bits "so as to have
//! no observable relationship to previous connection IDs issued for that
//! connection" — i.e. random. A balancer learns the CID length from its
//! configuration, exactly as it learns the server-ID and nonce lengths.
//!
//! §5.4 keyless nonce rule: the Nonce field MUST be filled "with bytes that
//! have no observable relationship to the field in previously issued connection
//! IDs". That means a cryptographically random nonce per CID, never a counter.
//! Randomness is also load-bearing for liveness: quinn's `Endpoint::new_cid`
//! loops until the generator produces a CID it has not already issued, so a
//! deterministic generator hangs the endpoint.
//!
//! Privacy cost, stated plainly (§5.3): "failure to define a key means that
//! observers can determine the assigned server of any connection, significantly
//! increasing the linkability of QUIC address migration." That is a deliberate
//! deviation from the `ConnectionIdGenerator` trait doc, which asks that CIDs
//! carry nothing an external observer can use to correlate them
//! (quinn-proto 0.11.16 `cid_generator.rs:11-17`). QUIC-LB's whole point is
//! that the balancer — an external observer of the CID — can read the server
//! ID. Operators trade migration unlinkability for stateless routing.

use std::fmt;

// quinn re-exports `ConnectionId` and `ConnectionIdGenerator` but not
// `InvalidCid`, and `quinn::proto` is a private extern-crate rename, so the
// trait's error type is only reachable through a direct quinn-proto dependency.
// The version is pinned to the one quinn 0.11 locks: two quinn-protos in the
// tree would make this a different trait than the endpoint config wants.
use quinn_proto::{ConnectionId, ConnectionIdGenerator, InvalidCid};

/// §3.2: the reserved config-rotation codepoint meaning "unroutable".
const RESERVED_CONFIG_ROTATION: u8 = 0b111;
/// §5.3: "The server ID length MUST be at least 1 octet."
const MIN_SERVER_ID_LEN: usize = 1;
/// §5.3: "The nonce length MUST be at least 4 octets."
const MIN_NONCE_LEN: usize = 4;
/// §5.3: "the server ID and nonce lengths MUST sum to 19 octets or less",
/// because QUIC version 1 caps connection IDs at 20 and the first octet takes
/// one of them.
const MAX_PLAINTEXT_BLOCK_LEN: usize = 19;

/// A rejected QUIC-LB configuration, with the draft bound it violated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuicLbConfigError {
    ServerIdTooShort,
    NonceTooShort(usize),
    BlockTooLong(usize),
    ReservedConfigRotation,
    ConfigRotationOutOfRange(u8),
}

impl fmt::Display for QuicLbConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ServerIdTooShort => write!(
                f,
                "quicLb.serverId must be at least {MIN_SERVER_ID_LEN} octet \
                 (draft-ietf-quic-load-balancers-21 §5.3)"
            ),
            Self::NonceTooShort(got) => write!(
                f,
                "quicLb.nonceLen must be at least {MIN_NONCE_LEN} octets, got {got} \
                 (draft-ietf-quic-load-balancers-21 §5.3)"
            ),
            Self::BlockTooLong(got) => write!(
                f,
                "quicLb.serverId length + nonceLen must be at most \
                 {MAX_PLAINTEXT_BLOCK_LEN} octets, got {got} \
                 (draft-ietf-quic-load-balancers-21 §5.3)"
            ),
            Self::ReservedConfigRotation => write!(
                f,
                "quicLb.configRotation must not be 0b111, which is reserved for \
                 unroutable connection IDs (draft-ietf-quic-load-balancers-21 §3.1, §3.2)"
            ),
            Self::ConfigRotationOutOfRange(got) => write!(
                f,
                "quicLb.configRotation must fit in 3 bits (0-6), got {got} \
                 (draft-ietf-quic-load-balancers-21 §3.1)"
            ),
        }
    }
}

/// A validated keyless QUIC-LB configuration for one server instance.
///
/// Every instance behind one balancer shares the nonce length, the server-ID
/// length and the config-rotation codepoint, and each carries a distinct server
/// ID. Distinct server IDs of equal length can never collide in the ID portion,
/// so two instances never claim each other's CIDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuicLbConfig {
    server_id: Vec<u8>,
    nonce_len: usize,
    config_rotation: u8,
}

impl QuicLbConfig {
    /// Checks every bound the draft places on a configuration. Callers surface
    /// the error verbatim; there is no clamping, because a silently adjusted
    /// length would leave the balancer decoding a different layout than the
    /// server writes.
    pub fn new(
        server_id: Vec<u8>,
        nonce_len: usize,
        config_rotation: u8,
    ) -> Result<Self, QuicLbConfigError> {
        if server_id.len() < MIN_SERVER_ID_LEN {
            return Err(QuicLbConfigError::ServerIdTooShort);
        }
        if nonce_len < MIN_NONCE_LEN {
            return Err(QuicLbConfigError::NonceTooShort(nonce_len));
        }
        let block = server_id.len().saturating_add(nonce_len);
        if block > MAX_PLAINTEXT_BLOCK_LEN {
            return Err(QuicLbConfigError::BlockTooLong(block));
        }
        if config_rotation == RESERVED_CONFIG_ROTATION {
            return Err(QuicLbConfigError::ReservedConfigRotation);
        }
        if config_rotation > RESERVED_CONFIG_ROTATION {
            return Err(QuicLbConfigError::ConfigRotationOutOfRange(config_rotation));
        }
        Ok(Self {
            server_id,
            nonce_len,
            config_rotation,
        })
    }

    pub fn server_id(&self) -> &[u8] {
        &self.server_id
    }

    pub fn nonce_len(&self) -> usize {
        self.nonce_len
    }

    pub fn config_rotation(&self) -> u8 {
        self.config_rotation
    }

    /// First octet + server ID + nonce. Fixed for the life of the endpoint.
    ///
    /// Minimum 6 octets, realistically 11 or more, against quinn's 8-octet
    /// default: QUIC-LB costs a few bytes of every packet header in both
    /// directions once the client starts using the server-issued CID.
    pub fn cid_len(&self) -> usize {
        1 + self.server_id.len() + self.nonce_len
    }
}

/// Reads the server ID out of a QUIC-LB connection ID.
///
/// Pure and keyless — the balancer side of this file. `server_id_len` comes
/// from the balancer's configuration, not from the wire; nothing in the CID
/// encodes it. Returns `None` when the CID is too short to hold a first octet
/// plus that many server-ID octets, which is how a caller distinguishes a
/// QUIC-LB CID from a random one issued by some other endpoint.
///
/// Callers that also route on the configuration must check the first octet's
/// top three bits themselves; a CID whose config rotation is 0b111 is
/// unroutable (§3.2) even though its bytes parse.
pub fn decode_server_id(cid: &[u8], server_id_len: usize) -> Option<&[u8]> {
    if server_id_len == 0 {
        return None;
    }
    // Saturating, not `1 + len`: this is a public decoder and the length comes
    // from a caller's configuration, so a nonsense length must return None the
    // way the TypeScript twin does, not overflow the addition in a debug build.
    cid.get(1..server_id_len.saturating_add(1))
}

/// Reads the config-rotation codepoint (§3.1) out of a connection ID.
pub fn decode_config_rotation(cid: &[u8]) -> Option<u8> {
    cid.first().map(|octet| octet >> 5)
}

mod generator;
pub use generator::{parse_quic_lb_options, QuicLbCidGenerator};

#[cfg(test)]
#[path = "quic_lb_tests.rs"]
mod tests;
