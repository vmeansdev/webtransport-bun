/**
 * TLS contract tests (P0.3): client caPem/serverName handling and invalid caPem rejection.
 */
import { describe, expect, it } from "bun:test";
import { connect, createServer } from "../../../src/index.js";
import {
	generateCertForNames,
	generateLocalhostCert,
} from "../../helpers/certs.js";
import {
	connectWithRetry,
	createLocalhostCertFixture,
} from "../../helpers/tls-setup.js";

const { generatedCert } = createLocalhostCertFixture();

/** Bounded connect: certificate failures settle fast, so no retry loop. */
function connectWithin(
	url: string,
	opts: Parameters<typeof connect>[1],
	timeoutMs = 5000,
): Promise<Awaited<ReturnType<typeof connect>>> {
	return Promise.race([
		connect(url, opts),
		Bun.sleep(timeoutMs).then(() => {
			throw new Error(`connectWithin: no settle within ${timeoutMs}ms`);
		}),
	]);
}

describe("certificate verification failures reject with E_TLS", () => {
	it("an issuer the client does not trust", async () => {
		const server = createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: generatedCert.certPem, keyPem: generatedCert.keyPem },
			onSession: () => {},
		});
		try {
			await expect(
				connectWithin(`https://127.0.0.1:${server.address.port}`, {}),
			).rejects.toMatchObject({ code: "E_TLS" });
		} finally {
			await server.close();
		}
	}, 15000);

	it("a certificate that is not valid for the requested name", async () => {
		const server = createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: generatedCert.certPem, keyPem: generatedCert.keyPem },
			onSession: () => {},
		});
		try {
			await expect(
				connectWithin(`https://127.0.0.1:${server.address.port}`, {
					tls: { caPem: generatedCert.certPem, serverName: "wrong.test" },
				}),
			).rejects.toMatchObject({ code: "E_TLS" });
		} finally {
			await server.close();
		}
	}, 15000);

	it("a server with no certificate for the requested server name", async () => {
		const server = createServer({
			host: "127.0.0.1",
			port: 0,
			tls: {
				certPem: generatedCert.certPem,
				keyPem: generatedCert.keyPem,
				unknownSniPolicy: "reject",
				sni: [
					{
						serverName: "known.test",
						certPem: generatedCert.certPem,
						keyPem: generatedCert.keyPem,
					},
				],
			},
			onSession: () => {},
		});
		try {
			await expect(
				connectWithin(`https://127.0.0.1:${server.address.port}`, {
					tls: { insecureSkipVerify: true, serverName: "unknown.test" },
				}),
			).rejects.toMatchObject({ code: "E_TLS" });
		} finally {
			await server.close();
		}
	}, 15000);

	it("keeps the browser name under strictW3CErrors", async () => {
		const server = createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: generatedCert.certPem, keyPem: generatedCert.keyPem },
			onSession: () => {},
		});
		try {
			await expect(
				connectWithin(`https://127.0.0.1:${server.address.port}`, {
					strictW3CErrors: true,
				}),
			).rejects.toMatchObject({ code: "E_TLS", name: "NetworkError" });
		} finally {
			await server.close();
		}
	}, 15000);
});

describe("TLS contract (P0.3)", () => {
	it("connect() validates serverCertificateHashes (BufferSource shape) before dialing", async () => {
		// Empty array = silent pinning downgrade.
		await expect(
			connect("https://127.0.0.1:65530", { serverCertificateHashes: [] }),
		).rejects.toMatchObject({
			code: "E_INVALID_ARGUMENT",
			message: expect.stringContaining("must be a non-empty array"),
		});
		// Wrong byte length (2 bytes, not 32).
		await expect(
			connect("https://127.0.0.1:65530", {
				serverCertificateHashes: [
					{ algorithm: "sha-256", value: new Uint8Array(2) },
				],
			}),
		).rejects.toMatchObject({
			code: "E_INVALID_ARGUMENT",
			message: expect.stringContaining("must be exactly 32 bytes"),
		});
		// Unsupported algorithm.
		await expect(
			connect("https://127.0.0.1:65530", {
				serverCertificateHashes: [
					{
						algorithm: "sha-384" as "sha-256",
						value: new Uint8Array(32),
					},
				],
			}),
		).rejects.toMatchObject({
			code: "E_UNSUPPORTED_ARGUMENT",
			message: expect.stringContaining("only supports algorithm"),
		});
	});

	it("connect with serverName override uses host for SNI (connect-path smoke)", async () => {
		const identity = {
			certPem: generatedCert.certPem,
			keyPem: generatedCert.keyPem,
		};
		const server = createServer({
			port: 0,
			tls: {
				...identity,
				sni: [{ serverName: "override.test", ...identity }],
				unknownSniPolicy: "reject",
			},
			onSession: () => {},
		});
		try {
			const client = await connectWithin(
				`https://127.0.0.1:${server.address.port}`,
				{ tls: { insecureSkipVerify: true, serverName: "override.test" } },
			);
			try {
				expect(server.metricsSnapshot().sniCertSelections).toBe(1);
				expect(server.metricsSnapshot().defaultCertSelections).toBe(0);
			} finally {
				client.close();
			}
		} finally {
			await server.close();
		}
	}, 15000);

	it("connect accepts client idleTimeoutMs and keepAliveIntervalMs and still connects", async () => {
		// Exercises the client liveness config plumbing (idle timeout + keep-alive)
		// and confirms the defaults/overrides don't break a normal connection.
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		try {
			const client = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { insecureSkipVerify: true, serverName: "localhost" },
					limits: { idleTimeoutMs: 20_000, keepAliveIntervalMs: 5_000 },
				},
			);
			expect(client.id).toBeDefined();
			client.close();
		} finally {
			await server.close();
		}
	}, 15000);

	it("connect with serverName and caPem passes strict SNI/cert verification", async () => {
		const server = createServer({
			port: 0,
			tls: { certPem: generatedCert.certPem, keyPem: generatedCert.keyPem },
			onSession: () => {},
		});

		try {
			const client = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: generatedCert.certPem, serverName: "localhost" },
				},
			);
			expect(client.id).toBeDefined();
			client.close();
		} finally {
			await server.close();
		}
	}, 20000);

	it("connect with caPem accepts option and is used for verification", async () => {
		const server = createServer({
			port: 0,
			tls: { certPem: generatedCert.certPem, keyPem: generatedCert.keyPem },
			onSession: () => {},
		});
		try {
			const client = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: generatedCert.certPem, serverName: "localhost" },
				},
			);
			expect(client.id).toBeDefined();
			client.close();
		} finally {
			await server.close();
		}
	}, 20000);

	it("allowPooling does not reuse an endpoint across distinct CA bundles", async () => {
		const foreign = generateLocalhostCert();
		if (!foreign) throw new Error("failed to generate foreign certificate");
		const server = createServer({
			port: 0,
			tls: { certPem: generatedCert.certPem, keyPem: generatedCert.keyPem },
			onSession: () => {},
		});

		try {
			const trusted = await connect(
				`https://127.0.0.1:${server.address.port}`,
				{
					allowPooling: true,
					tls: { caPem: generatedCert.certPem, serverName: "localhost" },
				},
			);
			trusted.close();

			await expect(
				connect(`https://127.0.0.1:${server.address.port}`, {
					allowPooling: true,
					tls: { caPem: foreign.certPem, serverName: "localhost" },
				}),
			).rejects.toMatchObject({ code: "E_TLS" });
		} finally {
			foreign.cleanup();
			await server.close();
		}
	}, 20000);

	it("connect with caPem containing no valid cert rejects with E_TLS", async () => {
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});

		try {
			await expect(
				connectWithin(`https://127.0.0.1:${server.address.port}`, {
					tls: {
						caPem: "-----BEGIN NOT-A-CERT-----\nxxx\n-----END NOT-A-CERT-----",
					},
				}),
			).rejects.toMatchObject({
				code: "E_TLS",
				message: expect.stringContaining("no valid CA certificate found"),
			});
		} finally {
			await server.close();
		}
	}, 15000);

	it("connect with malformed certificate PEM in caPem rejects with invalid CA PEM error", async () => {
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});

		try {
			await expect(
				connectWithin(`https://127.0.0.1:${server.address.port}`, {
					tls: {
						caPem:
							"-----BEGIN CERTIFICATE-----\n!!not-base64!!\n-----END CERTIFICATE-----",
					},
				}),
			).rejects.toMatchObject({
				code: "E_TLS",
				message: expect.stringContaining("invalid CA PEM"),
			});
		} finally {
			await server.close();
		}
	}, 15000);

	it("connect with parseable-but-invalid certificate in caPem rejects with no accepted certificates error", async () => {
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});

		try {
			// Valid PEM framing + base64 payload, but payload is not a valid X.509 cert.
			await expect(
				connectWithin(`https://127.0.0.1:${server.address.port}`, {
					tls: {
						caPem:
							"-----BEGIN CERTIFICATE-----\nAQIDBAUGBwgJCgsMDQ4PEA==\n-----END CERTIFICATE-----",
					},
				}),
			).rejects.toMatchObject({
				code: "E_TLS",
				message: expect.stringContaining("no certificates were accepted"),
			});
		} finally {
			await server.close();
		}
	}, 15000);

	// Regression: pinned-hash (serverCertificateHashes) connect must actually
	// work. The native verifier was built via WebPkiServerVerifier::builder(),
	// which resolves the process-default CryptoProvider and panicked the client
	// thread (no default installed) — masking every pinned connect as an
	// E_HANDSHAKE_TIMEOUT. No prior test did a live pinned connect, so it was
	// invisible. This connects with the server cert's real SHA-256 DER hash.
	it("connect with serverCertificateHashes (pinned) succeeds against the matching cert", async () => {
		// serverCertificateHashes requires a short-lived (<=14 days) ECDSA P-256
		// leaf per W3C — the native pin verifier enforces both.
		const shortCert = generateCertForNames(
			["localhost", "127.0.0.1"],
			10,
			"ec",
		);
		const { X509Certificate, createHash } = await import("node:crypto");
		// Hash the leaf (first PEM block), the cert the server actually presents.
		const leafPem = `${shortCert.certPem.split("-----END CERTIFICATE-----")[0]}-----END CERTIFICATE-----\n`;
		const der = new X509Certificate(leafPem).raw;
		const value = new Uint8Array(createHash("sha256").update(der).digest());
		const server = createServer({
			port: 0,
			tls: { certPem: shortCert.certPem, keyPem: shortCert.keyPem },
			onSession: () => {},
		});
		try {
			const client = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { serverName: "localhost" },
					serverCertificateHashes: [{ algorithm: "sha-256", value }],
				},
			);
			expect(client.id).toBeDefined();
			client.close();
		} finally {
			await server.close();
			shortCert.cleanup();
		}
	}, 15000);

	// The documented keyPem contract is "PEM private key", not "PKCS#8". openssl
	// emits PKCS#8 from `req -newkey ec`, so every other test here exercises only
	// that shape; `ecparam -genkey` emits SEC1, which is what operators hand us.
	it("accepts a SEC1 ECDSA server key and completes a pinned connect", async () => {
		const sec1Cert = generateCertForNames(
			["localhost", "127.0.0.1"],
			10,
			"ec",
			"sec1",
		);
		expect(sec1Cert.keyPem).toContain("BEGIN EC PRIVATE KEY");
		const { X509Certificate, createHash } = await import("node:crypto");
		const leafPem = `${sec1Cert.certPem.split("-----END CERTIFICATE-----")[0]}-----END CERTIFICATE-----\n`;
		const der = new X509Certificate(leafPem).raw;
		const value = new Uint8Array(createHash("sha256").update(der).digest());
		const server = createServer({
			port: 0,
			tls: { certPem: sec1Cert.certPem, keyPem: sec1Cert.keyPem },
			onSession: () => {},
		});
		try {
			const client = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { serverName: "localhost" },
					serverCertificateHashes: [{ algorithm: "sha-256", value }],
				},
			);
			expect(client.id).toBeDefined();
			client.close();
		} finally {
			await server.close();
			sec1Cert.cleanup();
		}
	}, 15000);
});
