#![expect(
    clippy::print_stdout,
    reason = "CLI output is the tool's interface; tests/stdout_contract.rs pins which stream each line uses"
)]
#[path = "g6_server/admission.rs"]
mod admission;
#[path = "g6_server/emitter.rs"]
mod emitter;
#[path = "g6_server/options.rs"]
mod options;
#[path = "g6_server/run.rs"]
mod run;
#[path = "g6_server/session_tasks.rs"]
mod session_tasks;
#[path = "g6_server/sessions.rs"]
mod sessions;
#[path = "g6_server/settings.rs"]
mod settings;
#[path = "g6_server/state.rs"]
mod state;
#[path = "g6_server/summary.rs"]
mod summary;
#[path = "g6_server/sys.rs"]
mod sys;
#[cfg(test)]
#[path = "g6_server_tests.rs"]
mod tests;

use reference::{g6_protocol, latency_probe};

use admission::*;
use emitter::*;
use options::*;
use run::*;
use session_tasks::*;
use sessions::*;
use settings::*;
use state::*;
use summary::*;
use sys::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let options = Options::parse().map_err(std::io::Error::other)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(run(options))
}
