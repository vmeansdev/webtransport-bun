import { describe, expect, it } from "bun:test";
import { connect, createServer } from "../../../src/index.js";
import {
	generateCertForNames,
	generateLocalhostCert,
} from "../../helpers/certs.js";
import { forEachWithTimeout, nextWithTimeout } from "../../helpers/harness.js";
import {
	connectWithRetry,
	createLocalhostCertFixture,
	createSniCertFixtures,
} from "../../helpers/tls-setup.js";

const { generatedCert } = createLocalhostCertFixture();
const {
	generatedWildcardDefaultCert,
	generatedWildcardCert,
	generatedWildcardExactCert,
} = createSniCertFixtures();

// A connect expected to fail the TLS handshake fails at once on every attempt,
// so retrying it for connectWithRetry's default 6 s only waits; 1.5 s still
// takes over ten attempts and the assertion is on the error they end with.
const REFUSED_CONNECT_RETRY_MS = 1500;

describe("TLS contract (P0.3)", () => {
	it("server.updateCert rotates identity and keeps server available", async () => {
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
			port: 0,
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
			const before = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: generatedCert.certPem, serverName: "localhost" },
				},
			);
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
					`https://127.0.0.1:${server.address.port}`,
					{
						tls: { caPem: generatedCert.certPem, serverName: "localhost" },
					},
					REFUSED_CONNECT_RETRY_MS,
				),
			).rejects.toMatchObject({ code: "E_TLS" });

			const after = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: nextCert.certPem, serverName: "localhost" },
				},
			);
			expect(after.id).toBeDefined();
			after.close();
			before.close();
		} finally {
			nextCert.cleanup();
			await server.close();
		}
	}, 25000);

	it("server.updateCert failure leaves current identity and live sessions intact", async () => {
		let resolveReady!: () => void;
		const ready = new Promise<void>((r) => {
			resolveReady = r;
		});
		const server = createServer({
			port: 0,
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
			const client = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: generatedCert.certPem, serverName: "localhost" },
				},
			);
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
			).rejects.toMatchObject({
				code: "E_TLS",
				message: expect.stringContaining("E_TLS: certificate rotation failed"),
			});

			await client.sendDatagram(new Uint8Array([7, 8, 9]));
			const iter = client.incomingDatagrams()[Symbol.asyncIterator]();
			const echoed = await nextWithTimeout(
				iter,
				3000,
				"tls failed rotation echoed datagram",
			);
			expect(echoed.done).toBe(false);
			expect(Array.from(echoed.value ?? [])).toEqual([7, 8, 9]);

			const after = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: generatedCert.certPem, serverName: "localhost" },
				},
			);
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
		await expect(
			Promise.resolve().then(() =>
				createServer({
					port: 0,
					tls: { certPem: badCert, keyPem: badKey },
					onSession: () => {},
				}),
			),
		).rejects.toMatchObject({ code: "E_TLS" });

		const server = createServer({
			port: 0,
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

		const withDefault = createServer({
			port: 0,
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
		const server = createServer({
			port: 0,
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
		const serverA = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});

		let serverBSession: any = null;
		let resolveServerBReady!: () => void;
		const serverBReady = new Promise<void>((r) => {
			resolveServerBReady = r;
		});
		const serverB = createServer({
			port: 0,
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

		const clientB = await connectWithRetry(
			`https://127.0.0.1:${serverB.address.port}`,
			{
				tls: { insecureSkipVerify: true },
			},
		);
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
		const server = createServer({
			port: 0,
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
			const apiClient = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: apiCert.certPem, serverName: "api.test" },
				},
			);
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
		const server = createServer({
			port: 0,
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
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: {
						caPem: wildcardCert.certPem,
						serverName: "www.example.test",
					},
				},
			);
			wildcardClient.close();

			const exactClient = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: {
						caPem: exactCert.certPem,
						serverName: "api.example.test",
					},
				},
			);
			exactClient.close();

			await expect(
				connectWithRetry(
					`https://127.0.0.1:${server.address.port}`,
					{
						tls: {
							caPem: wildcardCert.certPem,
							serverName: "api.dev.example.test",
						},
					},
					REFUSED_CONNECT_RETRY_MS,
				),
			).rejects.toMatchObject({ code: "E_TLS" });
			// A client that verifies *.example.test also refuses a wrongly routed
			// deep name locally. Isolate the server's own refusal on one attempt.
			const misses = server.metricsSnapshot().unknownSniRejectedCount;
			await expect(
				connect(`https://127.0.0.1:${server.address.port}`, {
					tls: { insecureSkipVerify: true, serverName: "api.dev.example.test" },
				}).then((client) => {
					client.close();
				}),
				"server must reject deep names",
			).rejects.toMatchObject({ code: "E_TLS" });
			expect(
				server.metricsSnapshot().unknownSniRejectedCount - misses,
				"deep name counted once",
			).toBe(1);
		} finally {
			await server.close();
		}
	}, 25000);

	it("rejects invalid wildcard server names in tls.sni", () => {
		expect(() =>
			createServer({
				port: 0,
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
		expect(() =>
			createServer({
				port: 0,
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
		const server = createServer({
			port: 0,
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
				connectWithRetry(
					`https://127.0.0.1:${server.address.port}`,
					{
						tls: { caPem: unknownCert.certPem, serverName: "unknown.test" },
					},
					REFUSED_CONNECT_RETRY_MS,
				),
			).rejects.toMatchObject({ code: "E_TLS" });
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
		const server = createServer({
			port: 0,
			tls: {
				certPem: defaultCert.certPem,
				keyPem: defaultCert.keyPem,
				sni: [
					{
						serverName: "api.example.test",
						certPem: generatedWildcardExactCert.certPem,
						keyPem: generatedWildcardExactCert.keyPem,
					},
				],
				unknownSniPolicy: "default",
			},
			onSession: () => {},
		});
		try {
			const check = () =>
				connect(`https://127.0.0.1:${server.address.port}`, {
					tls: { caPem: defaultCert.certPem, serverName: "unmatched.test" },
				}).then((client) => {
					client.close();
				});
			await expect(check(), "nonempty SNI fallback").resolves.toBeUndefined();
			const metrics = server.metricsSnapshot();
			expect(metrics.defaultCertSelections).toBe(1);
			expect(metrics.sniCertSelections).toBe(0);
			expect(metrics.unknownSniRejectedCount).toBe(0);
			await server.setUnknownSniPolicy("reject");
			await expect(
				check(),
				"same trusted fallback refused under reject",
			).rejects.toMatchObject({ code: "E_TLS" });
			expect(server.metricsSnapshot().unknownSniRejectedCount).toBe(1);
			await server.replaceSniCerts([]);
			await expect(
				check(),
				"empty SNI map always uses default",
			).resolves.toBeUndefined();
			expect(server.metricsSnapshot().defaultCertSelections).toBe(2);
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
		const server = createServer({
			port: 0,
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

			const first = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: apiOne.certPem, serverName: "api.one.test" },
				},
			);
			first.close();

			await server.upsertSniCert({
				serverName: "api.one.test",
				certPem: apiOneNext.certPem,
				keyPem: apiOneNext.keyPem,
			});

			await expect(
				connectWithRetry(
					`https://127.0.0.1:${server.address.port}`,
					{
						tls: { caPem: apiOne.certPem, serverName: "api.one.test" },
					},
					REFUSED_CONNECT_RETRY_MS,
				),
			).rejects.toMatchObject({ code: "E_TLS" });

			const updated = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: apiOneNext.certPem, serverName: "api.one.test" },
				},
			);
			updated.close();

			await server.setUnknownSniPolicy("default");
			expect(server.tlsSnapshot()).toEqual({
				sniServerNames: ["api.one.test"],
				unknownSniPolicy: "default",
			});

			const fallback = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: defaultCert.certPem, serverName: "unmatched.test" },
				},
			);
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
				connectWithRetry(
					`https://127.0.0.1:${server.address.port}`,
					{
						tls: { caPem: apiOneNext.certPem, serverName: "api.one.test" },
					},
					REFUSED_CONNECT_RETRY_MS,
				),
			).rejects.toMatchObject({ code: "E_TLS" });

			const second = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: apiTwo.certPem, serverName: "api.two.test" },
				},
			);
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
				`https://127.0.0.1:${server.address.port}`,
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
		const server = createServer({
			port: 0,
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
		const server = createServer({
			port: 0,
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
		const pems = {
			certPem: generatedCert.certPem,
			keyPem: generatedCert.keyPem,
		};
		const entry = (serverName: string) => ({ serverName, ...pems });
		const server = createServer({
			port: 0,
			tls: { ...pems, sni: [entry("  Seed.EXAMPLE. ")] },
			onSession: () => {},
		});
		const dup = (twin: string, name: string, normalized: string) =>
			`E_INVALID_ARGUMENT: tls rotation failed: duplicate serverName entry after normalization: "${twin}" conflicts with "${name}" as "${normalized}"`;
		try {
			expect(server.tlsSnapshot().sniServerNames).toEqual(["seed.example"]);
			await expect(
				server.updateTls({
					sni: [entry("bücher.example"), entry("xn--bcher-kva.example")],
				}),
				"duplicate keeps literal spellings",
			).rejects.toThrow(
				dup("xn--bcher-kva.example", "bücher.example", "xn--bcher-kva.example"),
			);
			await expect(
				server.updateTls({
					sniUpsert: [entry("bücher.example"), entry("xn--bcher-kva.example")],
				}),
				"duplicate keeps literal spellings",
			).rejects.toThrow(
				dup("xn--bcher-kva.example", "bücher.example", "xn--bcher-kva.example"),
			);
			await expect(
				server.updateTls({
					sniRemove: ["seed.example"],
					sniUpsert: [entry("Foo.example"), entry(" foo.EXAMPLE. ")],
				}),
				"duplicate keeps literal spellings",
			).rejects.toThrow(dup(" foo.EXAMPLE. ", "Foo.example", "foo.example"));
			await expect(
				server.replaceSniCerts([entry("A.example"), entry("a.EXAMPLE")]),
				"duplicate keeps literal spellings",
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

			const missingName = server.removeSniCert(" Missing.EXAMPLE. ");
			await expect(missingName).rejects.toMatchObject({
				code: "E_INVALID_ARGUMENT",
			});
			await expect(missingName).rejects.toThrow(
				/unknown serverName entry: missing\.example$/,
			);
			const missingIdn = server.updateTls({ sniRemove: ["BÜCHER.missing"] });
			await expect(missingIdn).rejects.toMatchObject({
				code: "E_INVALID_ARGUMENT",
			});
			await expect(missingIdn).rejects.toThrow(
				/unknown serverName entry: xn--bcher-kva\.missing$/,
			);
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
		const server = createServer({
			port: 0,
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
			const before = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: initialApi.certPem, serverName: "api.initial.test" },
				},
			);
			before.close();

			// Late removal validation fails after parsing all replacement inputs.
			// Confirm every part of the old configuration, including both live leaves.
			await expect(
				server.updateTls({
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
					sniRemove: ["absent.test"],
				}),
				"missing removal rejects entire patch",
			).rejects.toMatchObject({ code: "E_INVALID_ARGUMENT" });
			expect(server.tlsSnapshot(), "preserve snapshot on rejection").toEqual({
				sniServerNames: ["api.initial.test"],
				unknownSniPolicy: "reject",
			});
			const dial = (tls: { caPem: string; serverName?: string }) =>
				connect(`https://127.0.0.1:${server.address.port}`, { tls }).then(
					(client) => {
						client.close();
					},
				);
			await expect(
				dial({ caPem: initialDefault.certPem }),
				"preserve default on rejection",
			).resolves.toBeUndefined();
			await expect(
				dial({ caPem: initialApi.certPem, serverName: "api.initial.test" }),
				"preserve named leaf on rejection",
			).resolves.toBeUndefined();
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
			const after = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: nextApi.certPem, serverName: "api.next.test" },
				},
			);
			after.close();
			const fallback = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: nextDefault.certPem, serverName: "unmatched.test" },
				},
			);
			fallback.close();
			await expect(
				connectWithRetry(
					`https://127.0.0.1:${server.address.port}`,
					{
						tls: { caPem: initialApi.certPem, serverName: "api.initial.test" },
					},
					REFUSED_CONNECT_RETRY_MS,
				),
			).rejects.toMatchObject({ code: "E_TLS" });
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
		const server = createServer({
			port: 0,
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
			const sni = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: api.certPem, serverName: "api.patch.test" },
				},
			);
			sni.close();
			const fallback = await connectWithRetry(
				`https://127.0.0.1:${server.address.port}`,
				{
					tls: { caPem: nextDefault.certPem, serverName: "unmatched.test" },
				},
			);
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
});
