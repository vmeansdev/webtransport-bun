import Testing
import WebTransport

/// Runs a scenario and shuts the engine down. A scenario that hangs is
/// ended by the engine, which ends everything that waits on it.
func withEngine(
    serverThreads: UInt32? = nil,
    _ scenario: (WebTransportEngine) async throws -> Void
) async throws {
    let engine = try WebTransportEngine(serverThreads: serverThreads)
    let limit = Task {
        try await Task.sleep(for: .seconds(20))
        Issue.record("the scenario took too long")
        try await engine.shutdown(grace: .zero)
    }
    defer { limit.cancel() }
    try await scenario(engine)
    try await engine.shutdown()
}
