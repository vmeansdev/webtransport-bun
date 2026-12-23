import Foundation
import Testing
import WebTransport

private let insecure = ClientConfig(trust: .insecure)

/// The conformance scenarios, by the public classes of the package.
struct SessionTests {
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
            let request = try #require(await server.accept())
            #expect(request.path == "/chat?room=1")
            let peer = try await request.accept()
            try await scenario(
                Pair(engine: engine, server: server, client: connecting, peer: peer))
        }
    }

    @Test func aCloseReachesThePeer() async throws {
        try await withPair { pair in
            try pair.client.close(code: 7, reason: "done")
            #expect(try await pair.peer.closed() == Closed(code: 7, reason: "done"))
            #expect(try await pair.peer.acceptStream() == nil)
            #expect(try await pair.peer.receiveDatagrams() == nil)
        }
    }

    @Test func aDrainReachesThePeer() async throws {
        try await withPair { pair in
            pair.peer.drain()
            try await pair.client.draining()
            #expect(!pair.client.isClosed)
        }
    }

    @Test func anEchoOfAMegabyte() async throws {
        try await withPair { pair in
            let data = Data((0..<1_000_000).map { UInt8(truncatingIfNeeded: $0 &* 31) })
            let stream = try await pair.client.openStream()
            async let echoed: Void = {
                let stream = try #require(await pair.peer.acceptStream())
                for try await part in stream.incoming {
                    try await stream.write(part)
                }
                try await stream.finish()
            }()
            async let back = stream.readAll(limit: data.count)
            try await stream.write(data)
            try await stream.finish()
            let same = try await back == data
            #expect(same)
            try await echoed
        }
    }

    @Test func theCodesOfAResetAndAStop() async throws {
        try await withPair { pair in
            let stream = try await pair.client.openStream()
            try await stream.write(Data([1]))
            let received = try #require(await pair.peer.acceptStream())
            _ = try await received.read()
            try stream.reset(code: 41)
            do {
                _ = try await received.read()
                Issue.record("it was reset")
            } catch WebTransportError.StreamReset(let code, _) {
                #expect(code == 41)
            }
            try stream.stopReceiving(code: 42)
            do {
                for _ in 0..<2000 {
                    try await received.write(Data(count: 1000))
                    try await Task.sleep(for: .milliseconds(5))
                }
                Issue.record("it was stopped")
            } catch WebTransportError.StopSending(let code, _) {
                #expect(code == 42)
            }
        }
    }

    /// Half of the reads have nothing to wait for, so how many are cancelled
    /// does not hang on how fast the machine is.
    @Test func cancelledReadsLoseNothing() async throws {
        try await withPair { pair in
            let piece = 60
            let data = Data((0..<150 * piece).map { UInt8($0 % 251) })
            let stream = try await pair.client.openUniStream()
            try await stream.write(data[0..<piece])
            let received = try #require(await pair.peer.acceptUniStream())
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
                    got.append(try #require(await reading.value))
                } catch is CancellationError {
                    cancelled += 1
                }
            }
            #expect(cancelled > 50)
            try await stream.finish()
            while let part = try await received.read(max: 33) {
                got.append(part)
            }
            let same = got == data
            #expect(same)
        }
    }

    @Test func datagrams() async throws {
        try await withPair { pair in
            for i in 0..<50 {
                try await pair.client.sendDatagram(Data([UInt8(i)]))
            }
            var got: [Data] = []
            for try await batch in pair.peer.datagramBatches {
                got += batch
                if got.count == 50 { break }
            }
            #expect(Set(got).count == 50)
            do {
                try await pair.client.sendDatagram(Data(count: 100_000))
                Issue.record("it is too large")
            } catch WebTransportError.QueueFull {}
            let other = Data("all".utf8)
            #expect(try pair.server.mirrorDatagram(other, to: [pair.peer]).isEmpty)
            #expect(try await pair.client.receiveDatagrams() == [other])
        }
    }

    @Test(arguments: [0, 1025] as [UInt32])
    func anEngineRefusesACountOfThreadsOutOfRange(count: UInt32) {
        do {
            _ = try WebTransportEngine(serverThreads: count)
            Issue.record("it is out of range")
        } catch WebTransportError.InvalidArgument {
        } catch {
            Issue.record(error)
        }
    }

    @Test func oneServerThreadIsEnough() async throws {
        try await withEngine(serverThreads: 1) { engine in
            let server = try await engine.listen(ServerConfig(host: "127.0.0.1", selfSigned: true))
            async let connecting = engine.connect(
                to: "https://127.0.0.1:\(server.port)/", insecure)
            let peer = try await #require(await server.accept()).accept()
            let client = try await connecting
            try await client.sendDatagram(Data([7]))
            #expect(try await peer.receiveDatagrams() == [Data([7])])
        }
    }

    @Test func aRefusedRequest() async throws {
        try await withEngine { engine in
            let server = try await engine.listen(ServerConfig(host: "127.0.0.1", selfSigned: true))
            let url = "https://127.0.0.1:\(server.port)/"
            let connecting = Task { try await engine.connect(to: url, insecure) }
            try #require(await server.accept()).reject(.notFound)
            await #expect(throws: WebTransportError.self) { try await connecting.value }
        }
    }

    @Test func aCancelledConnectThrowsCancellation() async throws {
        try await withEngine { engine in
            let server = try await engine.listen(ServerConfig(host: "127.0.0.1", selfSigned: true))
            let url = "https://127.0.0.1:\(server.port)/"
            let connecting = Task { try await engine.connect(to: url, insecure) }
            _ = try await server.accept()
            connecting.cancel()
            await #expect(throws: CancellationError.self) { try await connecting.value }
        }
    }
}
