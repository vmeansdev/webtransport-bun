//! Modules shared by more than one reference binary. Each binary uses a
//! different subset, so they live in the library and are compiled once.

pub mod g6_protocol;
pub mod latency_probe;
