import Foundation
import WebTransportBindings

/// A client's request for a session. One that nothing refers to any more, or
/// whose handshake deadline passes, is refused with 403.
public final class WebTransportRequest: Sendable {
    private let raw: WebTransportBindings.Request
    public let details: RequestDetails

    init(_ raw: WebTransportBindings.Request) {
        self.raw = raw
        details = raw.details()
    }

    public var path: String { details.path }

    /// The first header field of this name, in any case.
    public func header(_ name: String) -> String? {
        details.headers.first { $0.name == name.lowercased() }?.value
    }

    public func accept() async throws -> WebTransportSession {
        WebTransportSession(try await raw.accept().result { try $0.takeSession() })
    }

    public func reject(_ rejection: Rejection = .forbidden) throws {
        try raw.reject(rejection: rejection)
    }
}

/// A listening server. It closes when nothing refers to it any more.
public final class WebTransportServer: Sendable {
    private let raw: WebTransportBindings.Server

    init(_ raw: WebTransportBindings.Server) {
        self.raw = raw
    }

    public var port: UInt16 { raw.port() }

    /// The next request for a session, or nil once the server is closed.
    public func accept() async throws -> WebTransportRequest? {
        try await raw.accept().result { try $0.takeRequest() }.map(WebTransportRequest.init)
    }

    /// The requests for sessions, until the server is closed.
    public var requests: Incoming<WebTransportRequest> {
        Incoming { try await self.accept() }
    }

    /// Changes the certificates of the handshakes that follow.
    public func updateTLS(_ change: TlsChange) throws {
        try raw.updateTls(change: change)
    }

    /// Sends one datagram to many sessions without waiting. Gives the errors
    /// of those it did not reach, by their place in `sessions`.
    @discardableResult
    public func mirrorDatagram(
        _ data: Data, to sessions: [WebTransportSession]
    ) throws -> [Int: WebTransportError] {
        let missed = try raw.mirrorDatagram(sessions: sessions.map(\.raw), data: data)
        return Dictionary(uniqueKeysWithValues: missed.map { (Int($0.key), $0.value) })
    }

    public func stats() throws -> ServerStats {
        try raw.stats()
    }

    /// The server's metrics as Prometheus text.
    public func prometheus(
        prefix: String = "webtransport_", labels: [String: String] = [:]
    ) throws -> String {
        try raw.prometheus(prefix: prefix, labels: labels)
    }

    /// Stops listening, closes every session and waits for them.
    public func close() async throws {
        try await raw.close().result { try $0.finish() }
    }
}
