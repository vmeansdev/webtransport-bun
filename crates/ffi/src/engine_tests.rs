use super::*;
use crate::config::wt_engine_config_init;
use std::mem::MaybeUninit;

fn server_threads(config: *const wt_engine_config) -> usize {
    let mut out = MaybeUninit::uninit();
    // SAFETY: `config` is null or filled in, and `out` is ours.
    assert_eq!(unsafe { wt_engine_new(config, Some(&mut out), None) }, 0);
    // SAFETY: a call that worked wrote the engine.
    let id = unsafe { out.assume_init() };
    let engine = handles::get::<EngineObject>(id).ok().unwrap();
    let count = engine.core.state().server_runtime().metrics().num_workers();
    // SAFETY: it takes no pointer.
    assert_eq!(unsafe { wt_engine_release(id) }, 0);
    count
}

#[test]
fn an_engine_runs_its_servers_on_the_threads_its_config_names() {
    let mut config = MaybeUninit::uninit();
    // SAFETY: `config` is ours.
    unsafe { wt_engine_config_init(Some(&mut config)) };
    // SAFETY: the call filled it in.
    let mut config = unsafe { config.assume_init() };
    assert_eq!(server_threads(&raw const config), 2);
    assert_eq!(server_threads(std::ptr::null()), 2);
    config.server_threads = 5;
    assert_eq!(server_threads(&raw const config), 5);
}
