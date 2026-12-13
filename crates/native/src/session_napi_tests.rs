/// `spawn_counted`'s own doc states the invariant this pins: "Every async
/// method on this handle goes through here: an operation invisible to the
/// counters is an operation that can pin the event loop past
/// `server.close()` with no evidence."
#[test]
fn every_async_session_method_goes_through_spawn_counted() {
    let source = format!(
        "{}\n{}",
        include_str!("session_napi.rs"),
        include_str!("session_napi/ops.rs")
    );
    let compact: String = source.split_whitespace().collect();
    assert_eq!(compact.matches(".spawn(").count(), 2);
    assert!(compact.contains("self.spawn_counted(env,kind,asyncmove{RUNTIME.spawn(fut)"));
    assert!(!compact.contains("tokio::spawn("));
    assert_eq!(
        source.matches("env.spawn_future(").count(),
        1,
        "the only raw env.spawn_future may be the one inside spawn_counted; \
         every async method must go through spawn_counted so an unsettled \
         operation stays visible to the close contract"
    );
    assert!(
        source.contains("Ok(send_datagram_batch_for_session(&id, prepared, elapsed, place).await)"),
        "the batched datagram send must be spawned counted, like its peers"
    );
}
