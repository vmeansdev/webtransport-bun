//! The N-API read group over the core's.

mod napi_handle;

pub use napi_handle::{GroupBatch, StreamReadGroup};

pub(crate) use webtransport_core::read_group::*;
