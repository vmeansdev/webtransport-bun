import CryptoKit
import Foundation
import Testing
import WebTransport

/// What a client takes a certificate for good by, on this platform.
struct TrustTests {
    private static let publicURL = ProcessInfo.processInfo.environment["WT_PUBLIC_URL"]

    private func text(_ name: String) throws -> String {
        let url = try #require(
            Bundle.module.url(forResource: name, withExtension: nil, subdirectory: "Certificates"))
        return try String(contentsOf: url, encoding: .utf8)
    }

    private func hash(ofPEM pem: String) throws -> Data {
        let body = pem.split(separator: "\n").filter { !$0.hasPrefix("-----") }.joined()
        return Data(SHA256.hash(data: try #require(Data(base64Encoded: body))))
    }

    private func connect(
        _ trust: Trust, host: String = "127.0.0.1", name: String? = nil
    ) async throws {
        try await withEngine { engine in
            let server = try await engine.listen(
                ServerConfig(
                    host: "127.0.0.1", certPem: text("leaf.pem"), keyPem: text("leaf.key")))
            let accepting = Task { try await server.accept()?.accept() }
            let session = try await engine.connect(
                to: "https://\(host):\(server.port)/",
                ClientConfig(trust: trust, serverName: name))
            let peer = try await accepting.value
            try await session.sendDatagram(Data([1]))
            #expect(try await peer?.receiveDatagrams() == [Data([1])])
        }
    }

    private func refused(_ trust: Trust, name: String? = nil) async throws {
        do {
            try await connect(trust, name: name)
            Issue.record("the certificate should be refused")
        } catch WebTransportError.Tls {}
    }

    @Test func anAuthorityOfItsOwn() async throws {
        try await connect(.authorities(pem: text("ca.pem")))
    }

    @Test func anAuthorityDoesNotVouchForAnotherName() async throws {
        try await refused(.authorities(pem: text("ca.pem")), name: "other.test")
    }

    @Test func aPinnedCertificate() async throws {
        try await connect(.pinned(hashes: [hash(ofPEM: text("leaf.pem"))]))
    }

    @Test func onlyThePinnedCertificate() async throws {
        try await refused(.pinned(hashes: [Data(count: 32)]))
    }

    @Test func theSystemDoesNotKnowTheAuthority() async throws {
        try await refused(.platform)
    }

    /// Needs the network, so it only runs when it is given a server:
    /// TEST_RUNNER_WT_PUBLIC_URL for xcodebuild, WT_PUBLIC_URL for swift test.
    @Test(.enabled(if: publicURL != nil, "WT_PUBLIC_URL is not set"))
    func theSystemKnowsAPublicAuthority() async throws {
        let url = try #require(Self.publicURL)
        try await withEngine { engine in
            let session = try await engine.connect(to: url)
            #expect(!session.isClosed)
        }
    }
}
