import Foundation
import WebTransportBindings

/// A session of a client or of a server. It closes with code 0 when nothing
/// refers to it any more.
public final class WebTransportSession: Sendable {
    let raw: WebTransportBindings.Session

    init(_ raw: WebTransportBindings.Session) {
        self.raw = raw
    }

    /// What log records name the session by.
    public var id: String { raw.id() }
    public var peerIP: String { raw.peerIp() }
    public var peerPort: UInt32 { raw.peerPort() }
    public var zeroRTT: ZeroRttState { raw.zeroRtt() }
    public var isClosed: Bool { raw.isClosed() }
    /// The largest datagram that can be sent now; 0 once it is closed.
    public var maxDatagramSize: Int { Int(raw.maxDatagramSize()) }

    // MARK: Streams

    /// Opens a stream in both directions, waiting up to `timeout` for a free
    /// slot or the peer's credit.
    public func openStream(timeout: Duration = .seconds(30)) async throws -> WebTransportStream {
        try await opened(raw.openBidi(timeoutMs: milliseconds(timeout)))
    }

    /// Opens a stream that only sends.
    public func openUniStream(
        timeout: Duration = .seconds(30)
    ) async throws -> WebTransportStream {
        try await opened(raw.openUni(timeoutMs: milliseconds(timeout)))
    }

    private func opened(
        _ opening: WebTransportBindings.Operation
    ) async throws -> WebTransportStream {
        guard let stream = try await opening.result({ try $0.takeStream() }) else {
            throw WebTransportError.SessionClosed(reason: "the session is over")
        }
        return WebTransportStream(stream)
    }

    /// The next stream of the peer in both directions, or nil once the
    /// session is over.
    public func acceptStream() async throws -> WebTransportStream? {
        try await raw.acceptBidi().result { try $0.takeStream() }.map(WebTransportStream.init)
    }

    /// The next stream that only the peer sends on.
    public func acceptUniStream() async throws -> WebTransportStream? {
        try await raw.acceptUni().result { try $0.takeStream() }.map(WebTransportStream.init)
    }

    /// The peer's streams in both directions, until the session is over.
    public var streams: Incoming<WebTransportStream> {
        Incoming { try await self.acceptStream() }
    }

    /// The streams that only the peer sends on.
    public var uniStreams: Incoming<WebTransportStream> {
        Incoming { try await self.acceptUniStream() }
    }

    // MARK: Datagrams

    /// Sends a datagram; false if it would have to wait.
    public func trySendDatagram(_ data: Data) throws -> Bool {
        do {
            try raw.trySendDatagram(data: data)
            return true
        } catch WebTransportError.WouldBlock {
            return false
        }
    }

    /// Sends a datagram, waiting for room until the backpressure timeout.
    public func sendDatagram(_ data: Data) async throws {
        if try !trySendDatagram(data) {
            try await raw.sendDatagram(data: data).result { try $0.finish() }
        }
    }

    /// Waits for a datagram and takes it with what else is there, up to `max`
    /// and 256. Nil once the session is over.
    public func receiveDatagrams(max: Int = 256) async throws -> [Data]? {
        let max = UInt32(clamping: max)
        return try await raw.readDatagrams(max: max).result { try $0.takeDatagrams() }
    }

    /// The datagrams that arrive, in batches, until the session is over.
    public var datagramBatches: Incoming<[Data]> {
        Incoming { try await self.receiveDatagrams() }
    }

    // MARK: The end

    /// Ends the session, telling the peer why. Only the first close counts.
    public func close(code: UInt32 = 0, reason: String = "") throws {
        try raw.close(code: code, reason: reason)
    }

    /// Waits for the end of the session, whoever closes it.
    public func closed() async throws -> Closed {
        try await raw.closed().result { try $0.takeClosed() }
    }

    /// Tells the peer the session goes away soon; it stays usable.
    public func drain() {
        raw.drain()
    }

    /// Waits for the peer to say so, or for the end of the session.
    public func draining() async throws {
        try await raw.draining().result { try $0.finish() }
    }

    /// Tells a client to open no more sessions on this connection. Does
    /// nothing, and returns false, on a client.
    @discardableResult
    public func goAway() -> Bool {
        raw.goAway()
    }

    public func stats() -> SessionStats {
        raw.stats()
    }

    public func connectionStats() throws -> ConnectionStats {
        try raw.connectionStats()
    }
}
