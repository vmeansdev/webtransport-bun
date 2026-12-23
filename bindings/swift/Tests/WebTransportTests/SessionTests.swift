import Foundation
import WebTransport
import XCTest

private let insecure = ClientConfig(trust: .insecure)

/// The conformance scenarios, by the public classes of the package.
final class SessionTests: XCTestCase {
    private struct Pair {
        let engine: WebTransportEngine
        let server: WebTransportServer
        let client: WebTransportSession
        let peer: WebTransportSession
    }

    private func withPair(_ scenario: (Pair) async throws -> Void) async throws {
        try await withEngine { engine in
            let server = try await engine.listen(ServerConfig(host: "127.0.0.1", selfSigned: true))
            let url = "https://127.0.0.1:\(server.port)/chat?room=1"
            async let connecting = engine.connect(to: url, insecure)
            let request = try await unwrapped(server.accept())
            XCTAssertEqual(request.path, "/chat?room=1")
            let peer = try await request.accept()
            try await scenario(
                Pair(engine: engine, server: server, client: connecting, peer: peer))
        }
    }

    private func unwrapped<Value>(_ value: Value?) throws -> Value {
        try XCTUnwrap(value)
    }

    func testACloseReachesThePeer() async throws {
        try await withPair { pair in
            try pair.client.close(code: 7, reason: "done")
            let closed = try await pair.peer.closed()
            XCTAssertEqual(closed, Closed(code: 7, reason: "done"))
            let stream = try await pair.peer.acceptStream()
            XCTAssertNil(stream)
            let datagrams = try await pair.peer.receiveDatagrams()
            XCTAssertNil(datagrams)
        }
    }

    func testADrainReachesThePeer() async throws {
        try await withPair { pair in
            pair.peer.drain()
            try await pair.client.draining()
            XCTAssertFalse(pair.client.isClosed)
        }
    }

    func testAnEchoOfAMegabyte() async throws {
        try await withPair { pair in
            let data = Data((0..<1_000_000).map { UInt8(truncatingIfNeeded: $0 &* 31) })
            let stream = try await pair.client.openStream()
            async let echoed: Void = {
                let accepted = try await pair.peer.acceptStream()
                let stream = try XCTUnwrap(accepted)
                for try await part in stream.incoming {
                    try await stream.write(part)
                }
                try await stream.finish()
            }()
            async let back = stream.readAll(limit: data.count)
            try await stream.write(data)
            try await stream.finish()
            let same = try await back == data
            XCTAssertTrue(same)
            try await echoed
        }
    }

    func testTheCodesOfAResetAndAStop() async throws {
        try await withPair { pair in
            let stream = try await pair.client.openStream()
            try await stream.write(Data([1]))
            let received = try await unwrapped(pair.peer.acceptStream())
            _ = try await received.read()
            try stream.reset(code: 41)
            do {
                _ = try await received.read()
                XCTFail("it was reset")
            } catch WebTransportError.StreamReset(let code, _) {
                XCTAssertEqual(code, 41)
            }
            try stream.stopReceiving(code: 42)
            do {
                for _ in 0..<2000 {
                    try await received.write(Data(count: 1000))
                    try await Task.sleep(for: .milliseconds(5))
                }
                XCTFail("it was stopped")
            } catch WebTransportError.StopSending(let code, _) {
                XCTAssertEqual(code, 42)
            }
        }
    }

    /// Half of the reads have nothing to wait for, so how many are cancelled
    /// does not hang on how fast the machine is.
    func testCancelledReadsLoseNothing() async throws {
        try await withPair { pair in
            let piece = 60
            let data = Data((0..<150 * piece).map { UInt8($0 % 251) })
            let stream = try await pair.client.openUniStream()
            try await stream.write(data[0..<piece])
            let received = try await unwrapped(pair.peer.acceptUniStream())
            var got = Data()
            var cancelled = 0
            for round in 2..<300 {
                let reading = Task { try await received.read(max: round % 5 == 0 ? 33 : 77) }
                if round % 2 == 0 {
                    let at = round / 2 * piece
                    try await stream.write(data[at..<at + piece])
                }
                try await Task.sleep(for: .microseconds(round % 7 * 100))
                reading.cancel()
                do {
                    got.append(try await unwrapped(reading.value))
                } catch is CancellationError {
                    cancelled += 1
                }
            }
            XCTAssertGreaterThan(cancelled, 50)
            try await stream.finish()
            while let part = try await received.read(max: 33) {
                got.append(part)
            }
            XCTAssertTrue(got == data)
        }
    }

    func testDatagrams() async throws {
        try await withPair { pair in
            for i in 0..<50 {
                try await pair.client.sendDatagram(Data([UInt8(i)]))
            }
            var got: [Data] = []
            for try await batch in pair.peer.datagramBatches {
                got += batch
                if got.count == 50 { break }
            }
            XCTAssertEqual(Set(got).count, 50)
            do {
                try await pair.client.sendDatagram(Data(count: 100_000))
                XCTFail("it is too large")
            } catch WebTransportError.QueueFull {}
            let other = Data("all".utf8)
            XCTAssertTrue(try pair.server.mirrorDatagram(other, to: [pair.peer]).isEmpty)
            let mirrored = try await pair.client.receiveDatagrams()
            XCTAssertEqual(mirrored, [other])
        }
    }

    func testARefusedRequest() async throws {
        try await withEngine { engine in
            let server = try await engine.listen(ServerConfig(host: "127.0.0.1", selfSigned: true))
            let url = "https://127.0.0.1:\(server.port)/"
            let connecting = Task { try await engine.connect(to: url, insecure) }
            try await unwrapped(server.accept()).reject(.notFound)
            do {
                _ = try await connecting.value
                XCTFail("it was refused")
            } catch is WebTransportError {}
        }
    }

    func testACancelledConnectThrowsCancellation() async throws {
        try await withEngine { engine in
            let server = try await engine.listen(ServerConfig(host: "127.0.0.1", selfSigned: true))
            let url = "https://127.0.0.1:\(server.port)/"
            let connecting = Task { try await engine.connect(to: url, insecure) }
            _ = try await server.accept()
            connecting.cancel()
            do {
                _ = try await connecting.value
                XCTFail("it was cancelled")
            } catch is CancellationError {}
        }
    }
}
