//! N-API stream handles over the core's.

mod bidi_napi;
mod sink_napi;
mod uni_recv_napi;
mod uni_send_napi;
mod write_chunk;

pub use bidi_napi::ClientBidiStreamHandle;
pub use sink_napi::sink_buffer_refs_live_for_tests;
pub use uni_recv_napi::ClientUniRecvHandle;
pub use uni_send_napi::ClientUniSendHandle;
pub use write_chunk::WriteChunk;

pub(crate) use webtransport_core::client_stream::*;
