import Foundation
import WebTransportBindings

/// A stream in one or both directions. One read and one write at a time.
///
/// When nothing refers to it any more it stops receiving, and resets what it
/// was sending unless it was finished.
public final class WebTransportStream: Sendable {
    let raw: WebTransportBindings.Stream

    init(_ raw: WebTransportBindings.Stream) {
        self.raw = raw
    }

    public var canSend: Bool { raw.canSend() }
    public var canReceive: Bool { raw.canReceive() }

    /// What is there, up to `max` bytes, or nil after the peer's end.
    public func read(max: Int = 65536) async throws -> Data? {
        let max = UInt32(clamping: max)
        return try await raw.read(max: max).result { try $0.takeBytes() }
    }

    /// Everything up to the peer's end. Throws if it is more than `limit`.
    public func readAll(limit: Int) async throws -> Data {
        var all = Data()
        while let part = try await read(max: min(limit - all.count + 1, 1 << 20)) {
            all.append(part)
            if all.count > limit {
                throw WebTransportError.LimitExceeded(
                    reason: "the stream has more than \(limit) bytes")
            }
        }
        return all
    }

    /// What arrives, in parts, until the peer's end.
    public var incoming: Incoming<Data> {
        Incoming { try await self.read() }
    }

    /// Queues the bytes, waiting for room. Cancelled halfway, it resets the
    /// stream.
    public func write(_ data: Data) async throws {
        try await raw.write(data: data).result { try $0.finish() }
    }

    /// Ends the sending side and waits until the peer has all of it.
    public func finish() async throws {
        try await raw.finish().result { try $0.finish() }
    }

    /// Drops what is not sent yet and tells the peer `code`.
    public func reset(code: UInt32 = 0) throws {
        try raw.reset(code: code)
    }

    /// Asks the peer, with `code`, to stop sending.
    public func stopReceiving(code: UInt32 = 0) throws {
        try raw.stopSending(code: code)
    }
}
