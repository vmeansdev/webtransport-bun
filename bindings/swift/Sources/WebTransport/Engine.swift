import WebTransportBindings

/// The threads servers and clients run on. A process seldom needs more than
/// one, and without a `shutdown` peers find out about its end by timeout.
public final class WebTransportEngine: Sendable {
    private let raw: WebTransportBindings.Engine

    /// All servers of the engine share `serverThreads` threads, 1 to 1024, or
    /// 2 by default.
    public init(serverThreads: UInt32? = nil) throws {
        raw = try WebTransportBindings.Engine(serverThreads: serverThreads)
    }

    /// Connects to an `https` URL.
    public func connect(
        to url: String, _ config: ClientConfig = ClientConfig()
    ) async throws -> WebTransportSession {
        let connecting = try raw.connect(url: url, config: config)
        return WebTransportSession(try await connecting.result { try $0.takeSession() })
    }

    /// Binds a socket and starts to listen.
    public func listen(_ config: ServerConfig) async throws -> WebTransportServer {
        let starting = try raw.listen(config: config)
        return WebTransportServer(try await starting.result { try $0.takeServer() })
    }

    /// What servers and clients with `log` set report.
    public var logs: Incoming<LogRecord> {
        Incoming { try await self.raw.readLog().result { try $0.takeLog() } }
    }

    public func poolStats() -> PoolStats {
        raw.poolStats()
    }

    /// Takes the tickets for 0-RTT that connects with this `trust` collected,
    /// as a token for `importTickets` in this process.
    public func exportTickets(
        trust: Trust = .platform, serverName: String? = nil
    ) throws -> String? {
        try raw.exportTickets(trust: trust, serverName: serverName)
    }

    /// Gives them back. False if the token was used before.
    public func importTickets(_ token: String, trust: Trust = .platform) throws -> Bool {
        try raw.importTickets(trust: trust, token: token)
    }

    /// Closes every server and session, waits for them for up to `grace` and
    /// stops the threads.
    public func shutdown(grace: Duration = .seconds(5)) async throws {
        try await raw.shutdown(graceMs: milliseconds(grace)).result { try $0.finish() }
    }
}
