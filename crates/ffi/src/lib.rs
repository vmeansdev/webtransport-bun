//! The C ABI of WebTransport: handles, completion queues and plain structs
//! over `webtransport-core`. `docs/RFC_GENERIC_CORE.md` §5 is its contract.
#![expect(
    non_camel_case_types,
    reason = "the types carry the names the C header gives them"
)]
#![expect(
    unsafe_code,
    reason = "a C ABI is made of pointers; every block says why it holds"
)]

pub mod buffer;
pub mod config;
pub mod datagram;
pub mod engine;
pub mod experimental;
pub mod fault;
pub mod handles;
pub mod log;
pub mod mirror;
pub mod queue;
pub mod raw;
pub mod request;
mod ring;
pub mod server;
pub mod session;
pub mod stats;
pub mod stream;
mod sync;
pub mod vault;

/// Major version in the upper 16 bits, minor in the lower.
pub const WT_ABI_VERSION: u32 = 1 << 16;

raw::export! {
    /// The version the library was built with. A caller built for another
    /// major version must not go on.
    fn wt_abi_version() -> u32 {
        WT_ABI_VERSION
    }
}
