//! What the Swift and Python packages are generated from. They wrap this in
//! what their languages expect; an application uses those, not this.

pub mod config;
pub mod datagram;
pub mod engine;
pub mod error;
pub mod operation;
mod returned;
pub mod server;
pub mod session;
pub mod stats;
pub mod stream;

uniffi::setup_scaffolding!();
