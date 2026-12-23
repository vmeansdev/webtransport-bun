use super::*;

#[test]
fn an_engine_runs_its_servers_on_the_threads_it_was_asked_for() {
    for (asked, given) in [(None, 2), (Some(1), 1), (Some(5), 5)] {
        let engine = Engine::new(asked).unwrap();
        let workers = engine.core.state().server_runtime().metrics().num_workers();
        assert_eq!(workers, given);
    }
}

#[test]
fn an_engine_refuses_a_count_out_of_range() {
    for asked in [0, 1025] {
        let refused = Engine::new(Some(asked)).err().unwrap();
        assert!(matches!(refused, WebTransportError::InvalidArgument { .. }));
    }
}
