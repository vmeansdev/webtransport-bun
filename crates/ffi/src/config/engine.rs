//! `wt_engine_config`.

use crate::fault::{Fault, init};
use crate::raw::{self, Out, export};
use webtransport_core::engine::EngineConfig;

/// What an engine is made with.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_engine_config {
    pub struct_size: u32,
    /// Threads that all servers of the engine share, 1 to 1024, or 0 for the
    /// default of 2. More cost CPU and help only once those are saturated.
    pub server_threads: u32,
}

impl wt_engine_config {
    const DEFAULT: Self = Self {
        struct_size: size_of::<Self>() as u32,
        server_threads: 0,
    };

    /// # Safety
    /// `from` is null or a `wt_engine_config`.
    pub(crate) unsafe fn read(from: *const Self) -> Result<EngineConfig, Fault> {
        let own = if from.is_null() {
            Self::DEFAULT
        } else {
            // SAFETY: the same contract, and the struct starts with its size.
            unsafe { raw::config(from, Self::DEFAULT) }?
        };
        Ok(EngineConfig {
            server_threads: (own.server_threads != 0).then_some(own.server_threads as usize),
        })
    }
}

export! {
    /// Fills in the defaults.
    fn wt_engine_config_init(config: Out<'_, wt_engine_config>) -> () {
        init(config, wt_engine_config::DEFAULT);
    }
}
