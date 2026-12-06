/**
 * TLS contract tests (P0.3): client caPem/serverName handling and invalid caPem rejection.
 */
import { describe, it, expect } from "bun:test";
import { connect, createServer } from "../src/index.js";
import { forEachWithTimeout, nextWithTimeout } from "./helpers/harness.js";
import {
	generateCertForNames,
	generateLocalhostCert,
} from "./helpers/certs.js";
import { nextPort } from "./helpers/network.js";

const generatedCert = generateLocalhostCert();
const generatedWildcardDefaultCert = generateCertForNames([
	"default.test",
	"127.0.0.1",
]);
const generatedWildcardCert = generateCertForNames(["*.example.test"]);
const generatedWildcardExactCert = generateCertForNames(["api.example.test"]);

process.once("exit", () => {
	generatedCert?.cleanup();
	generatedWildcardDefaultCert?.cleanup();
	generatedWildcardCert?.cleanup();
	generatedWildcardExactCert?.cleanup();
});

async function connectWithRetry(
	url: string,
	opts: Parameters<typeof connect>[1],
	timeoutMs = 6000,
): Promise<Awaited<ReturnType<typeof connect>>> {
	const deadline = Date.now() + timeoutMs;
	let lastErr: unknown;
	while (Date.now() < deadline) {
		try {
			return await connect(url, opts);
		} catch (err) {
			lastErr = err;
			await Bun.sleep(100);
		}
	}
	throw lastErr ?? new Error("connectWithRetry: timed out");
}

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
		if (!generatedCert) return;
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
		if (!generatedCert) return;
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
		if (!generatedCert) return;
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
		if (!generatedCert) return;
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
		).rejects.toThrow(/must be a non-empty array/);
		// Wrong byte length (2 bytes, not 32).
		await expect(
			connect("https://127.0.0.1:65530", {
				serverCertificateHashes: [
					{ algorithm: "sha-256", value: new Uint8Array(2) },
				],
			}),
		).rejects.toThrow(/must be exactly 32 bytes/);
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
		).rejects.toThrow(/only supports algorithm/);
	});

	it("connect with serverName override uses host for SNI (connect-path smoke)", async () => {
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});

		const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
			tls: { insecureSkipVerify: true, serverName: "localhost" },
		});
		try {
			expect(client.id).toBeDefined();
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("connect accepts client idleTimeoutMs and keepAliveIntervalMs and still connects", async () => {
		// Exercises the client liveness config plumbing (idle timeout + keep-alive)
		// and confirms the defaults/overrides don't break a normal connection.
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		try {
			const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { insecureSkipVerify: true, serverName: "localhost" },
				limits: { idleTimeoutMs: 20_000, keepAliveIntervalMs: 5_000 },
			});
			expect(client.id).toBeDefined();
			client.close();
		} finally {
			await server.close();
		}
	}, 15000);

	it("connect with serverName and caPem passes strict SNI/cert verification (when certs available)", async () => {
		if (!generatedCert) return;
		const port = nextPort(24460, 2000);

		const server = createServer({
			port,
			tls: { certPem: generatedCert.certPem, keyPem: generatedCert.keyPem },
			onSession: () => {},
		});

		try {
			const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: generatedCert.certPem, serverName: "localhost" },
			});
			expect(client.id).toBeDefined();
			client.close();
		} finally {
			await server.close();
		}
	}, 20000);

	it("connect with caPem accepts option and is used for verification", async () => {
		if (!generatedCert) {
			return;
		}
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: { certPem: generatedCert.certPem, keyPem: generatedCert.keyPem },
			onSession: () => {},
		});
		try {
			const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: generatedCert.certPem, serverName: "localhost" },
			});
			expect(client.id).toBeDefined();
			client.close();
		} finally {
			await server.close();
		}
	}, 20000);

	it("allowPooling does not reuse an endpoint across distinct CA bundles", async () => {
		if (!generatedCert) return;
		const foreign = generateLocalhostCert();
		if (!foreign) throw new Error("failed to generate foreign certificate");
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: { certPem: generatedCert.certPem, keyPem: generatedCert.keyPem },
			onSession: () => {},
		});

		try {
			const trusted = await connect(`https://127.0.0.1:${port}`, {
				allowPooling: true,
				tls: { caPem: generatedCert.certPem, serverName: "localhost" },
			});
			trusted.close();

			await expect(
				connect(`https://127.0.0.1:${port}`, {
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
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});

		try {
			await expect(
				connectWithRetry(`https://127.0.0.1:${port}`, {
					tls: {
						caPem: "-----BEGIN NOT-A-CERT-----\nxxx\n-----END NOT-A-CERT-----",
					},
				}),
			).rejects.toThrow(/E_TLS/);
		} finally {
			await server.close();
		}
	}, 15000);

	it("connect with malformed certificate PEM in caPem rejects with invalid CA PEM error", async () => {
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});

		try {
			await expect(
				connectWithRetry(`https://127.0.0.1:${port}`, {
					tls: {
						caPem:
							"-----BEGIN CERTIFICATE-----\n!!not-base64!!\n-----END CERTIFICATE-----",
					},
				}),
			).rejects.toThrow(/E_TLS: invalid CA PEM/);
		} finally {
			await server.close();
		}
	}, 15000);

	it("connect with parseable-but-invalid certificate in caPem rejects with no accepted certificates error", async () => {
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});

		try {
			// Valid PEM framing + base64 payload, but payload is not a valid X.509 cert.
			await expect(
				connectWithRetry(`https://127.0.0.1:${port}`, {
					tls: {
						caPem:
							"-----BEGIN CERTIFICATE-----\nAQIDBAUGBwgJCgsMDQ4PEA==\n-----END CERTIFICATE-----",
					},
				}),
			).rejects.toThrow(
				/E_TLS: CA PEM parsed but no certificates were accepted/,
			);
		} finally {
			await server.close();
		}
	}, 15000);

	it("server.updateCert rotates identity and keeps server available", async () => {
		if (!generatedCert) return;
		const port = nextPort(24460, 2000);
		const nextCert = generateLocalhostCert();
		if (!nextCert) {
			throw new Error("failed to generate next certificate");
		}
		let serverSession: any = null;
		let resolveReady!: () => void;
		const ready = new Promise<void>((r) => {
			resolveReady = r;
		});
		const server = createServer({
			port,
			tls: { certPem: generatedCert.certPem, keyPem: generatedCert.keyPem },
			onSession: async (s) => {
				serverSession = s;
				resolveReady();
				await forEachWithTimeout(
					s.incomingDatagrams(),
					5000,
					"tls rotate identity incoming datagram",
					async (datagram) => {
						await s.sendDatagram(datagram);
					},
				);
			},
		});

		try {
			const before = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: generatedCert.certPem, serverName: "localhost" },
			});
			await Promise.race([
				ready,
				Bun.sleep(3000).then(() => {
					throw new Error("timeout waiting for pre-rotation session");
				}),
			]);

			await server.updateCert({
				certPem: nextCert.certPem,
				keyPem: nextCert.keyPem,
			});

			await before.sendDatagram(new Uint8Array([1, 2, 3, 4]));
			const iter = before.incomingDatagrams()[Symbol.asyncIterator]();
			const echoed = await nextWithTimeout(
				iter,
				3000,
				"tls rotate identity echoed datagram",
			);
			expect(echoed.done).toBe(false);
			expect(Array.from(echoed.value ?? [])).toEqual([1, 2, 3, 4]);

			await expect(
				connectWithRetry(
					`https://127.0.0.1:${port}`,
					{
						tls: { caPem: generatedCert.certPem, serverName: "localhost" },
					},
					1500,
				),
			).rejects.toMatchObject({ code: "E_TLS" });

			const after = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: nextCert.certPem, serverName: "localhost" },
			});
			expect(after.id).toBeDefined();
			after.close();
			before.close();
		} finally {
			nextCert.cleanup();
			await server.close();
		}
	}, 25000);

	it("server.updateCert failure leaves current identity and live sessions intact", async () => {
		if (!generatedCert) return;
		const port = nextPort(24460, 2000);
		let resolveReady!: () => void;
		const ready = new Promise<void>((r) => {
			resolveReady = r;
		});
		const server = createServer({
			port,
			tls: {
				certPem: generatedCert.certPem,
				keyPem: generatedCert.keyPem,
			},
			onSession: async (s) => {
				resolveReady();
				await forEachWithTimeout(
					s.incomingDatagrams(),
					5000,
					"tls failed rotation incoming datagram",
					async (datagram) => {
						await s.sendDatagram(datagram);
					},
				);
			},
		});

		try {
			const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: generatedCert.certPem, serverName: "localhost" },
			});
			await Promise.race([
				ready,
				Bun.sleep(3000).then(() => {
					throw new Error("timeout waiting for initial session");
				}),
			]);
			await expect(
				server.updateCert({
					certPem:
						"-----BEGIN CERTIFICATE-----\n!!not-base64!!\n-----END CERTIFICATE-----",
					keyPem:
						"-----BEGIN PRIVATE KEY-----\n!!not-base64!!\n-----END PRIVATE KEY-----",
				}),
			).rejects.toThrow(/E_TLS: certificate rotation failed/);

			await client.sendDatagram(new Uint8Array([7, 8, 9]));
			const iter = client.incomingDatagrams()[Symbol.asyncIterator]();
			const echoed = await nextWithTimeout(
				iter,
				3000,
				"tls failed rotation echoed datagram",
			);
			expect(echoed.done).toBe(false);
			expect(Array.from(echoed.value ?? [])).toEqual([7, 8, 9]);

			const after = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: generatedCert.certPem, serverName: "localhost" },
			});
			expect(after.id).toBeDefined();
			after.close();
			client.close();
		} finally {
			await server.close();
		}
	}, 25000);

	it("the same invalid PEM is E_TLS from createServer and from every rotation call", async () => {
		const badCert =
			"-----BEGIN CERTIFICATE-----\n!!not-base64!!\n-----END CERTIFICATE-----";
		const badKey =
			"-----BEGIN PRIVATE KEY-----\n!!not-base64!!\n-----END PRIVATE KEY-----";
		expect(() =>
			createServer({
				port: nextPort(24460, 2000),
				tls: { certPem: badCert, keyPem: badKey },
				onSession: () => {},
			}),
		).toThrow(/E_TLS/);

		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		try {
			await expect(
				server.updateCert({ certPem: badCert, keyPem: badKey }),
			).rejects.toMatchObject({ code: "E_TLS" });
			await expect(
				server.updateTls({ certPem: badCert, keyPem: badKey }),
			).rejects.toMatchObject({ code: "E_TLS" });
		} finally {
			await server.close();
		}

		if (!generatedCert) return;
		const withDefault = createServer({
			port: nextPort(24460, 2000),
			tls: { certPem: generatedCert.certPem, keyPem: generatedCert.keyPem },
			onSession: () => {},
		});
		try {
			await expect(
				withDefault.upsertSniCert({
					serverName: "api.bad.test",
					certPem: badCert,
					keyPem: badKey,
				}),
			).rejects.toMatchObject({ code: "E_TLS" });
			await expect(
				withDefault.replaceSniCerts([
					{ serverName: "api.bad.test", certPem: badCert, keyPem: badKey },
				]),
			).rejects.toMatchObject({ code: "E_TLS" });
		} finally {
			await withDefault.close();
		}
	}, 20000);

	it("a rotation refused for a reason other than TLS material is E_INVALID_ARGUMENT", async () => {
		if (!generatedCert) return;
		const server = createServer({
			port: nextPort(24460, 2000),
			tls: { certPem: generatedCert.certPem, keyPem: generatedCert.keyPem },
			onSession: () => {},
		});
		try {
			await expect(
				server.removeSniCert("never-added.example.test"),
			).rejects.toMatchObject({ code: "E_INVALID_ARGUMENT" });
		} finally {
			await server.close();
		}
	}, 20000);

	it("server.updateCert does not close sessions owned by another server instance", async () => {
		const portA = nextPort(24760, 2000);
		const portB = nextPort(25060, 2000);
		const serverA = createServer({
			port: portA,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});

		let serverBSession: any = null;
		let resolveServerBReady!: () => void;
		const serverBReady = new Promise<void>((r) => {
			resolveServerBReady = r;
		});
		const serverB = createServer({
			port: portB,
			tls: { certPem: "", keyPem: "" },
			onSession: async (s) => {
				serverBSession = s;
				resolveServerBReady();
				await forEachWithTimeout(
					s.incomingDatagrams(),
					5000,
					"tls serverB incoming datagram",
					async () => undefined,
				);
			},
		});

		const clientB = await connectWithRetry(`https://127.0.0.1:${portB}`, {
			tls: { insecureSkipVerify: true },
		});
		try {
			await Promise.race([
				serverBReady,
				Bun.sleep(2000).then(() => {
					throw new Error("timeout waiting for server B session");
				}),
			]);
			await serverA.updateCert({
				certPem: generatedCert?.certPem ?? "",
				keyPem: generatedCert?.keyPem ?? "",
			});
			await expect(
				serverBSession.sendDatagram(new Uint8Array(64)),
			).resolves.toBe(undefined);
		} finally {
			clientB.close();
			await serverB.close();
			await serverA.close();
		}
	}, 25000);

	it("server selects hostname-specific certificates from tls.sni", async () => {
		const defaultCert = generateCertForNames(["default.test", "127.0.0.1"]);
		const apiCert = generateCertForNames(["api.test"]);
		if (!defaultCert || !apiCert) {
			throw new Error("failed to generate SNI certificates");
		}
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: {
				certPem: defaultCert.certPem,
				keyPem: defaultCert.keyPem,
				sni: [
					{
						serverName: "api.test",
						certPem: apiCert.certPem,
						keyPem: apiCert.keyPem,
					},
				],
			},
			onSession: () => {},
		});
		try {
			const apiClient = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: apiCert.certPem, serverName: "api.test" },
			});
			apiClient.close();
			const metrics = server.metricsSnapshot();
			expect(metrics.sniCertSelections).toBeGreaterThanOrEqual(1);
		} finally {
			await server.close();
			apiCert.cleanup();
			defaultCert.cleanup();
		}
	}, 20000);

	it("wildcard SNI matches a single subdomain label and exact hostnames take precedence", async () => {
		const defaultCert = generatedWildcardDefaultCert;
		const wildcardCert = generatedWildcardCert;
		const exactCert = generatedWildcardExactCert;
		if (!defaultCert || !wildcardCert || !exactCert) {
			throw new Error("failed to generate wildcard certificates");
		}
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: {
				certPem: defaultCert.certPem,
				keyPem: defaultCert.keyPem,
				sni: [
					{
						serverName: "*.example.test",
						certPem: wildcardCert.certPem,
						keyPem: wildcardCert.keyPem,
					},
					{
						serverName: "api.example.test",
						certPem: exactCert.certPem,
						keyPem: exactCert.keyPem,
					},
				],
			},
			onSession: () => {},
		});
		try {
			const wildcardClient = await connectWithRetry(
				`https://127.0.0.1:${port}`,
				{
					tls: {
						caPem: wildcardCert.certPem,
						serverName: "www.example.test",
					},
				},
			);
			wildcardClient.close();

			const exactClient = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: {
					caPem: exactCert.certPem,
					serverName: "api.example.test",
				},
			});
			exactClient.close();

			await expect(
				connectWithRetry(`https://127.0.0.1:${port}`, {
					tls: {
						caPem: wildcardCert.certPem,
						serverName: "api.dev.example.test",
					},
				}),
			).rejects.toThrow(/E_TLS|certificate|peer/i);
		} finally {
			await server.close();
		}
	}, 25000);

	it("rejects invalid wildcard server names in tls.sni", () => {
		if (!generatedCert) return;
		expect(() =>
			createServer({
				port: nextPort(24460, 2000),
				tls: {
					certPem: generatedCert.certPem,
					keyPem: generatedCert.keyPem,
					sni: [
						{
							serverName: "api.*.example.test",
							certPem: generatedCert.certPem,
							keyPem: generatedCert.keyPem,
						},
					],
				},
				onSession: () => {},
			}),
		).toThrow(/E_INVALID_ARGUMENT: .*wildcard serverName/);
	});

	it("rejects duplicate SNI names after normalization with both original inputs in the error", () => {
		if (!generatedCert) return;
		expect(() =>
			createServer({
				port: nextPort(24460, 2000),
				tls: {
					certPem: generatedCert.certPem,
					keyPem: generatedCert.keyPem,
					sni: [
						{
							serverName: "bücher.example.test",
							certPem: generatedCert.certPem,
							keyPem: generatedCert.keyPem,
						},
						{
							serverName: "xn--bcher-kva.example.test",
							certPem: generatedCert.certPem,
							keyPem: generatedCert.keyPem,
						},
					],
				},
				onSession: () => {},
			}),
		).toThrow(
			/E_INVALID_ARGUMENT: .*duplicate serverName entry after normalization: "xn--bcher-kva\.example\.test" conflicts with "bücher\.example\.test" as "xn--bcher-kva\.example\.test"/,
		);
	});

	it("unknown SNI rejects by default", async () => {
		const defaultCert = generateCertForNames(["default.test", "127.0.0.1"]);
		const apiCert = generateCertForNames(["api.test"]);
		const unknownCert = generateCertForNames(["unknown.test"]);
		if (!defaultCert || !apiCert || !unknownCert) {
			throw new Error("failed to generate certificates");
		}
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: {
				certPem: defaultCert.certPem,
				keyPem: defaultCert.keyPem,
				sni: [
					{
						serverName: "api.test",
						certPem: apiCert.certPem,
						keyPem: apiCert.keyPem,
					},
				],
			},
			onSession: () => {},
		});
		try {
			await expect(
				connectWithRetry(`https://127.0.0.1:${port}`, {
					tls: { caPem: unknownCert.certPem, serverName: "unknown.test" },
				}),
			).rejects.toThrow(/E_TLS|certificate|peer/i);
			const metrics = server.metricsSnapshot();
			expect(metrics.unknownSniRejectedCount).toBeGreaterThanOrEqual(1);
		} finally {
			await server.close();
			apiCert.cleanup();
			unknownCert.cleanup();
			defaultCert.cleanup();
		}
	}, 20000);

	it("unknown SNI can fall back to the default certificate", async () => {
		const defaultCert = generateCertForNames([
			"fallback.test",
			"unmatched.test",
			"127.0.0.1",
		]);
		if (!defaultCert) {
			throw new Error("failed to generate fallback certificate");
		}
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: {
				certPem: defaultCert.certPem,
				keyPem: defaultCert.keyPem,
				unknownSniPolicy: "default",
			},
			onSession: () => {},
		});
		try {
			const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: defaultCert.certPem, serverName: "unmatched.test" },
			});
			client.close();
			const metrics = server.metricsSnapshot();
			expect(metrics.defaultCertSelections).toBeGreaterThanOrEqual(1);
		} finally {
			await server.close();
			defaultCert.cleanup();
		}
	}, 20000);

	it("incremental SNI TLS management supports upsert, replace, remove, policy updates, and snapshots", async () => {
		const defaultCert = generateCertForNames([
			"default.test",
			"unmatched.test",
			"127.0.0.1",
		]);
		const apiOne = generateCertForNames(["api.one.test"]);
		const apiOneNext = generateCertForNames(["api.one.test"]);
		const apiTwo = generateCertForNames(["api.two.test"]);
		if (!defaultCert || !apiOne || !apiOneNext || !apiTwo) {
			throw new Error("failed to generate incremental SNI certificates");
		}
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: {
				certPem: defaultCert.certPem,
				keyPem: defaultCert.keyPem,
			},
			onSession: () => {},
		});
		try {
			expect(server.tlsSnapshot()).toEqual({
				sniServerNames: [],
				unknownSniPolicy: "reject",
			});

			await server.upsertSniCert({
				serverName: "API.ONE.TEST",
				certPem: apiOne.certPem,
				keyPem: apiOne.keyPem,
			});
			expect(server.tlsSnapshot()).toEqual({
				sniServerNames: ["api.one.test"],
				unknownSniPolicy: "reject",
			});

			const first = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: apiOne.certPem, serverName: "api.one.test" },
			});
			first.close();

			await server.upsertSniCert({
				serverName: "api.one.test",
				certPem: apiOneNext.certPem,
				keyPem: apiOneNext.keyPem,
			});

			await expect(
				connectWithRetry(`https://127.0.0.1:${port}`, {
					tls: { caPem: apiOne.certPem, serverName: "api.one.test" },
				}),
			).rejects.toThrow(/E_TLS|certificate|peer/i);

			const updated = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: apiOneNext.certPem, serverName: "api.one.test" },
			});
			updated.close();

			await server.setUnknownSniPolicy("default");
			expect(server.tlsSnapshot()).toEqual({
				sniServerNames: ["api.one.test"],
				unknownSniPolicy: "default",
			});

			const fallback = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: defaultCert.certPem, serverName: "unmatched.test" },
			});
			fallback.close();

			await server.replaceSniCerts([
				{
					serverName: "api.two.test",
					certPem: apiTwo.certPem,
					keyPem: apiTwo.keyPem,
				},
			]);
			expect(server.tlsSnapshot()).toEqual({
				sniServerNames: ["api.two.test"],
				unknownSniPolicy: "default",
			});

			await expect(
				connectWithRetry(`https://127.0.0.1:${port}`, {
					tls: { caPem: apiOneNext.certPem, serverName: "api.one.test" },
				}),
			).rejects.toThrow(/E_TLS|certificate|peer/i);

			const second = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: apiTwo.certPem, serverName: "api.two.test" },
			});
			second.close();

			await server.removeSniCert("api.two.test");
			expect(server.tlsSnapshot()).toEqual({
				sniServerNames: [],
				unknownSniPolicy: "default",
			});

			await expect(server.removeSniCert("api.two.test")).rejects.toThrow(
				/E_INVALID_ARGUMENT: tls rotation failed: unknown serverName entry/,
			);

			const postRemovalFallback = await connectWithRetry(
				`https://127.0.0.1:${port}`,
				{
					tls: { caPem: defaultCert.certPem, serverName: "unmatched.test" },
				},
			);
			postRemovalFallback.close();

			const metrics = server.metricsSnapshot();
			expect(metrics.sniCertSelections).toBeGreaterThanOrEqual(3);
			expect(metrics.defaultCertSelections).toBeGreaterThanOrEqual(2);
		} finally {
			await server.close();
			defaultCert.cleanup();
			apiOne.cleanup();
			apiOneNext.cleanup();
			apiTwo.cleanup();
		}
	}, 30000);

	it("incremental SNI APIs reject the dev self-signed fallback until a default cert is installed", async () => {
		const apiCert = generateCertForNames(["api.dev.test"]);
		if (!apiCert) {
			throw new Error("failed to generate dev SNI certificate");
		}
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		try {
			await expect(
				server.upsertSniCert({
					serverName: "api.dev.test",
					certPem: apiCert.certPem,
					keyPem: apiCert.keyPem,
				}),
			).rejects.toThrow(
				/E_INVALID_ARGUMENT: tls rotation failed: SNI management requires a non-empty default certPem\/keyPem/,
			);
			await expect(server.setUnknownSniPolicy("default")).rejects.toThrow(
				/E_INVALID_ARGUMENT: tls rotation failed: SNI management requires a non-empty default certPem\/keyPem/,
			);
			await expect(server.replaceSniCerts([])).rejects.toThrow(
				/E_INVALID_ARGUMENT: tls rotation failed: SNI management requires a non-empty default certPem\/keyPem/,
			);
		} finally {
			await server.close();
			apiCert.cleanup();
		}
	}, 20000);

	it("replaceSniCerts rejects duplicate normalized names with both original inputs in the error", async () => {
		if (!generatedCert) return;
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: {
				certPem: generatedCert.certPem,
				keyPem: generatedCert.keyPem,
			},
			onSession: () => {},
		});
		try {
			await expect(
				server.replaceSniCerts([
					{
						serverName: "bücher.example.test",
						certPem: generatedCert.certPem,
						keyPem: generatedCert.keyPem,
					},
					{
						serverName: "xn--bcher-kva.example.test",
						certPem: generatedCert.certPem,
						keyPem: generatedCert.keyPem,
					},
				]),
			).rejects.toThrow(
				/E_INVALID_ARGUMENT: tls rotation failed: duplicate serverName entry after normalization: "xn--bcher-kva\.example\.test" conflicts with "bücher\.example\.test" as "xn--bcher-kva\.example\.test"/,
			);
		} finally {
			await server.close();
		}
	}, 20000);

	// The same cases run against the WASM server in wasm-create-server.test.ts;
	// both engines follow crates/conformance/sni-server-names.json.
	it("SNI names are stored normalized and every entry point refuses a twin after normalization", async () => {
		if (!generatedCert) return;
		const pems = {
			certPem: generatedCert.certPem,
			keyPem: generatedCert.keyPem,
		};
		const entry = (serverName: string) => ({ serverName, ...pems });
		const server = createServer({
			port: nextPort(24460, 2000),
			tls: { ...pems, sni: [entry("  Seed.EXAMPLE. ")] },
			onSession: () => {},
		});
		const dup = (twin: string, name: string, normalized: string) =>
			new RegExp(
				`E_INVALID_ARGUMENT: .*duplicate serverName entry after normalization: "${twin}" conflicts with "${name}" as "${normalized}"`,
			);
		try {
			expect(server.tlsSnapshot().sniServerNames).toEqual(["seed.example"]);
			await expect(
				server.updateTls({
					sni: [entry("bücher.example"), entry("xn--bcher-kva.example")],
				}),
			).rejects.toThrow(
				dup("xn--bcher-kva.example", "bücher.example", "xn--bcher-kva.example"),
			);
			await expect(
				server.updateTls({
					sniUpsert: [entry("bücher.example"), entry("xn--bcher-kva.example")],
				}),
			).rejects.toThrow(
				dup("xn--bcher-kva.example", "bücher.example", "xn--bcher-kva.example"),
			);
			await expect(
				server.updateTls({
					sniRemove: ["seed.example"],
					sniUpsert: [entry("Foo.example"), entry(" foo.EXAMPLE. ")],
				}),
			).rejects.toThrow(dup(" foo.EXAMPLE. ", "Foo.example", "foo.example"));
			await expect(
				server.replaceSniCerts([entry("A.example"), entry("a.EXAMPLE")]),
			).rejects.toThrow(dup("a.EXAMPLE", "A.example", "a.example"));
			// Nothing from the refused batches was applied.
			expect(server.tlsSnapshot().sniServerNames).toEqual(["seed.example"]);

			await server.upsertSniCert(entry("BÜCHER.Example"));
			await server.upsertSniCert(entry("*.Wild.EXAMPLE."));
			expect(server.tlsSnapshot().sniServerNames).toEqual([
				"*.wild.example",
				"seed.example",
				"xn--bcher-kva.example",
			]);

			await server.removeSniCert("bücher.EXAMPLE.");
			await server.updateTls({ sniRemove: ["*.WILD.example"] });
			expect(server.tlsSnapshot().sniServerNames).toEqual(["seed.example"]);

			await expect(server.removeSniCert(" Missing.EXAMPLE. ")).rejects.toThrow(
				/unknown serverName entry: missing\.example$/,
			);
			await expect(
				server.updateTls({ sniRemove: ["BÜCHER.missing"] }),
			).rejects.toThrow(/unknown serverName entry: xn--bcher-kva\.missing$/);
			await expect(server.removeSniCert("bad name")).rejects.toThrow(
				/E_INVALID_ARGUMENT: .*invalid serverName: bad name/,
			);
			// Names that could never match a handshake are refused too.
			for (const [bad, detail] of [
				[
					"127.0.0.1",
					/serverName must be a DNS name, not an IP address: 127\.0\.0\.1/,
				],
				["a.123", /serverName must be a DNS name, not an IP address: a\.123/],
				["-a.example", /invalid serverName: -a\.example/],
				["a..example", /invalid serverName: a\.\.example/],
				[`${"a".repeat(64)}.example`, /invalid serverName: a{64}\.example/],
			] as const) {
				await expect(server.upsertSniCert(entry(bad))).rejects.toThrow(
					new RegExp(`E_INVALID_ARGUMENT: .*${detail.source}`),
				);
				await expect(server.removeSniCert(bad)).rejects.toThrow(
					new RegExp(`E_INVALID_ARGUMENT: .*${detail.source}`),
				);
			}
			expect(server.tlsSnapshot().sniServerNames).toEqual(["seed.example"]);
		} finally {
			await server.close();
		}
	}, 20000);

	it("server.updateTls atomically replaces SNI certificates and unknown-SNI policy", async () => {
		const initialDefault = generateCertForNames(["initial.test", "127.0.0.1"]);
		const initialApi = generateCertForNames(["api.initial.test"]);
		const nextDefault = generateCertForNames([
			"next.test",
			"unmatched.test",
			"127.0.0.1",
		]);
		const nextApi = generateCertForNames(["api.next.test"]);
		if (!initialDefault || !initialApi || !nextDefault || !nextApi) {
			throw new Error("failed to generate updateTls certificates");
		}
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: {
				certPem: initialDefault.certPem,
				keyPem: initialDefault.keyPem,
				sni: [
					{
						serverName: "api.initial.test",
						certPem: initialApi.certPem,
						keyPem: initialApi.keyPem,
					},
				],
			},
			onSession: () => {},
		});
		try {
			const before = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: initialApi.certPem, serverName: "api.initial.test" },
			});
			before.close();
			await server.updateTls({
				certPem: nextDefault.certPem,
				keyPem: nextDefault.keyPem,
				unknownSniPolicy: "default",
				sni: [
					{
						serverName: "api.next.test",
						certPem: nextApi.certPem,
						keyPem: nextApi.keyPem,
					},
				],
			});
			const after = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: nextApi.certPem, serverName: "api.next.test" },
			});
			after.close();
			const fallback = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: nextDefault.certPem, serverName: "unmatched.test" },
			});
			fallback.close();
			await expect(
				connectWithRetry(`https://127.0.0.1:${port}`, {
					tls: { caPem: initialApi.certPem, serverName: "api.initial.test" },
				}),
			).rejects.toThrow(/E_TLS|certificate|peer/i);
		} finally {
			await server.close();
			initialDefault.cleanup();
			initialApi.cleanup();
			nextDefault.cleanup();
			nextApi.cleanup();
		}
	}, 30000);

	it("server.updateTls is a patch: omitted fields keep their value, sni: [] clears the map", async () => {
		const initialDefault = generateCertForNames(["initial.test", "127.0.0.1"]);
		const api = generateCertForNames(["api.patch.test"]);
		const extra = generateCertForNames(["extra.patch.test"]);
		const nextDefault = generateCertForNames([
			"next.test",
			"unmatched.test",
			"127.0.0.1",
		]);
		if (!initialDefault || !api || !extra || !nextDefault) {
			throw new Error("failed to generate updateTls patch certificates");
		}
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: {
				certPem: initialDefault.certPem,
				keyPem: initialDefault.keyPem,
				unknownSniPolicy: "default",
				sni: [
					{
						serverName: "api.patch.test",
						certPem: api.certPem,
						keyPem: api.keyPem,
					},
				],
			},
			onSession: () => {},
		});
		try {
			// The hazard case: a default-pair-only update used to drop the SNI map
			// and reset the policy.
			await server.updateTls({
				certPem: nextDefault.certPem,
				keyPem: nextDefault.keyPem,
			});
			expect(server.tlsSnapshot()).toEqual({
				sniServerNames: ["api.patch.test"],
				unknownSniPolicy: "default",
			});
			const sni = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: api.certPem, serverName: "api.patch.test" },
			});
			sni.close();
			const fallback = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { caPem: nextDefault.certPem, serverName: "unmatched.test" },
			});
			fallback.close();

			await server.updateTls({ unknownSniPolicy: "reject" });
			expect(server.tlsSnapshot()).toEqual({
				sniServerNames: ["api.patch.test"],
				unknownSniPolicy: "reject",
			});

			await server.updateTls({
				sniRemove: ["API.patch.test"],
				sniUpsert: [
					{
						serverName: "extra.patch.test",
						certPem: extra.certPem,
						keyPem: extra.keyPem,
					},
				],
			});
			expect(server.tlsSnapshot().sniServerNames).toEqual(["extra.patch.test"]);

			await server.updateTls({});
			expect(server.tlsSnapshot().sniServerNames).toEqual(["extra.patch.test"]);
			await server.updateTls({ sni: [] });
			expect(server.tlsSnapshot()).toEqual({
				sniServerNames: [],
				unknownSniPolicy: "reject",
			});
		} finally {
			await server.close();
			initialDefault.cleanup();
			api.cleanup();
			extra.cleanup();
			nextDefault.cleanup();
		}
	}, 30000);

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
		if (!shortCert) return;
		const { X509Certificate, createHash } = await import("node:crypto");
		// Hash the leaf (first PEM block), the cert the server actually presents.
		const leafPem = `${shortCert.certPem.split("-----END CERTIFICATE-----")[0]}-----END CERTIFICATE-----\n`;
		const der = new X509Certificate(leafPem).raw;
		const value = new Uint8Array(createHash("sha256").update(der).digest());
		const port = nextPort(24460, 2000);
		const server = createServer({
			port,
			tls: { certPem: shortCert.certPem, keyPem: shortCert.keyPem },
			onSession: () => {},
		});
		try {
			const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { serverName: "localhost" },
				serverCertificateHashes: [{ algorithm: "sha-256", value }],
			});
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
		if (!sec1Cert) return;
		expect(sec1Cert.keyPem).toContain("BEGIN EC PRIVATE KEY");
		const { X509Certificate, createHash } = await import("node:crypto");
		const leafPem = `${sec1Cert.certPem.split("-----END CERTIFICATE-----")[0]}-----END CERTIFICATE-----\n`;
		const der = new X509Certificate(leafPem).raw;
		const value = new Uint8Array(createHash("sha256").update(der).digest());
		const port = nextPort(26520, 2000);
		const server = createServer({
			port,
			tls: { certPem: sec1Cert.certPem, keyPem: sec1Cert.keyPem },
			onSession: () => {},
		});
		try {
			const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { serverName: "localhost" },
				serverCertificateHashes: [{ algorithm: "sha-256", value }],
			});
			expect(client.id).toBeDefined();
			client.close();
		} finally {
			await server.close();
			sec1Cert.cleanup();
		}
	}, 15000);
});
