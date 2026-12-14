/**
 * Wasm W3C facade option surface (Phase 5) — always runs when wasm pkg exists.
 * Complements parity-options.test.ts (which also supports WEBTRANSPORT_PARITY_BACKEND=wasm).
 */

import { describe, expect, test } from "bun:test";
import {
	E_INVALID_ARGUMENT,
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	type WebTransportError,
} from "../../../src/shared/errors.js";
import {
	connectWasm,
	createWasmServer,
	normalizeWasmEndpointOptions,
	serveOverUdp,
	WasmWebTransport,
} from "../../../src/wasm/api.js";
import { validateWasmWebTransportOptions } from "../../../src/wasm/facade/wasm-webtransport.js";
import { serverCertificateHashes } from "../../../src/wasm/server/wasm-cert.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

describe.skipIf(!wasmAvailable)("wasm facade options (Phase 5)", () => {
	test("validateWasmWebTransportOptions applies the rule new WasmWebTransport(session, options) applies", async () => {
		const relay = new InMemoryRelay();
		const server = createWasmServer(
			wasm,
			relay.endpoint({ address: "127.0.0.1", port: 4481 }),
			() => {},
			"127.0.0.1:4481",
			"127.0.0.1:5481",
		);
		const outcome = (call: () => unknown) => {
			try {
				call();
				return "accepted";
			} catch (e) {
				const error = e as WebTransportError;
				return { code: error.code, name: error.name, message: error.message };
			}
		};
		try {
			const { session, manager } = await connectWasm(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 5481 }),
				"localhost",
				"127.0.0.1:5481",
				"127.0.0.1:4481",
			);
			try {
				const valid: unknown[] = [
					{ bogus: 1 }, // Unknown Web IDL dictionary members are ignored.
					undefined,
					// As `new WebTransport(session, null)` on native: no options.
					null,
					{},
					{ strictW3CErrors: true, datagramsReadableType: "bytes" },
				];
				const invalid: unknown[] = [
					{ datagramsReadableType: "stream" },
					{ strictW3CErrors: "yes" },
					{ congestionControl: "low-latency" },
					{ congestionControl: "invalid" },
					{ allowPooling: false },
					{ requireUnreliable: true },
					{
						allowPooling: true,
						serverCertificateHashes: [
							{ algorithm: "sha-256", value: new Uint8Array(32) },
						],
					},
					{ strictW3CErrors: true, congestionControl: "throughput" },
				];
				for (const options of [...valid, ...invalid]) {
					const viaValidator = outcome(() =>
						validateWasmWebTransportOptions(options as never),
					);
					const viaConstructor = outcome(() => {
						new WasmWebTransport(session, options as never).close();
					});
					if (valid.includes(options)) expect(viaValidator).toBe("accepted");
					else expect(viaValidator).toMatchObject({ code: E_INVALID_ARGUMENT });
					expect({ options, result: viaValidator }).toEqual({
						options,
						result: viaConstructor,
					});
				}
				expect(
					outcome(() =>
						validateWasmWebTransportOptions({
							strictW3CErrors: true,
							congestionControl: "throughput",
						} as never),
					),
				).toEqual({
					code: E_INVALID_ARGUMENT,
					name: "TypeError",
					message:
						"E_INVALID_ARGUMENT: congestionControl cannot apply to an existing session; pass it when connecting",
				});
			} finally {
				await manager.close();
			}
		} finally {
			await server.close();
		}
	});

	test("connectWasm applies allowPooling / requireUnreliable / congestionControl and the facade reports the session's", async () => {
		const relay = new InMemoryRelay();
		const serverAddr = { address: "127.0.0.1", port: 4433 };
		const clientAddr = { address: "127.0.0.1", port: 5544 };
		const server = createWasmServer(
			wasm,
			relay.endpoint(serverAddr),
			() => {},
			"127.0.0.1:4433",
			"127.0.0.1:5544",
			normalizeWasmEndpointOptions({ wtMaxSessions: 2 }),
		);
		try {
			const { session, manager } = await connectWasm(
				wasm,
				relay.endpoint(clientAddr),
				"localhost",
				"127.0.0.1:5544",
				"127.0.0.1:4433",
				{
					wtMaxSessions: 2,
					allowPooling: true,
					requireUnreliable: true,
					congestionControl: "low-latency",
				},
			);
			const wt = new WasmWebTransport(session);
			// The engine session and the draining resolver are internals, not
			// members a caller can reach, as on the native facade.
			expect("session" in wt).toBe(false);
			expect("resolveDraining" in wt).toBe(false);
			expect(WasmWebTransport.supportsReliableOnly).toBe(false);
			expect(wt.congestionControl).toBe("low-latency");
			expect(typeof wt.createSendGroup).toBe("function");
			const stats = await wt.getStats();
			expect(stats.datagrams.droppedIncoming).toBe(0);
			wt.close();
			await manager.close();
		} finally {
			await server.close();
		}
	});

	describe("connectWasm takes the W3C connect-time options", () => {
		const dial = (
			relay: InMemoryRelay,
			serverPort: number,
			clientPort: number,
			opts: Parameters<typeof connectWasm>[5],
		) =>
			connectWasm(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: clientPort }),
				"localhost",
				`127.0.0.1:${clientPort}`,
				`127.0.0.1:${serverPort}`,
				opts,
			);

		async function pinnedServer(relay: InMemoryRelay, port: number) {
			return serveOverUdp(
				wasm,
				(localAddress, localPort) =>
					Promise.resolve(
						relay.endpoint({ address: localAddress, port: localPort }),
					),
				{ localAddress: "127.0.0.1", localPort: port, onSession: () => {} },
			);
		}

		test("serverCertificateHashes pins the server: the live hash connects, another is E_TLS", async () => {
			const relay = new InMemoryRelay();
			const { manager: server, certHashBase64 } = await pinnedServer(
				relay,
				4471,
			);
			try {
				const { session, manager } = await dial(relay, 4471, 5571, {
					serverCertificateHashes: serverCertificateHashes({
						hashBase64: certHashBase64,
					}),
				});
				session.close();
				await manager.close();
				await expect(
					dial(relay, 4471, 5572, {
						limits: { handshakeTimeoutMs: 1000 },
						serverCertificateHashes: [
							{ algorithm: "sha-256", value: new Uint8Array(32) },
						],
					}),
				).rejects.toMatchObject({ code: E_TLS });
			} finally {
				await server.close();
			}
		});

		test("connect-time options are refused before anything is dialed, with the native messages", async () => {
			let packets = 0;
			class CountingRelay extends InMemoryRelay {
				override endpoint(addr: Parameters<InMemoryRelay["endpoint"]>[0]) {
					const udp = super.endpoint(addr);
					udp.send = () => {
						packets++;
					};
					return udp;
				}
			}
			const relay = new CountingRelay();
			const pin = [
				{ algorithm: "sha-256" as const, value: new Uint8Array(32) },
			];
			const cases: Array<[Parameters<typeof connectWasm>[5], RegExp, string]> =
				[
					[
						{ congestionControl: "invalid" as "default" },
						/congestionControl must be/,
						"TypeError",
					],
					[
						{ allowPooling: true, serverCertificateHashes: pin },
						/cannot be used with allowPooling=true/,
						"NotSupportedError",
					],
					[
						{ allowPooling: true, certHashBase64: "AAAA" },
						/^E_UNSUPPORTED_ARGUMENT: certHashBase64 cannot be used with allowPooling=true$/,
						"NotSupportedError",
					],
					[
						{ allowPooling: true, enable0Rtt: true },
						/^E_UNSUPPORTED_ARGUMENT: enable0Rtt cannot be used with allowPooling=true$/,
						"NotSupportedError",
					],
					[
						{ serverCertificateHashes: [] },
						/must be a non-empty array/,
						"TypeError",
					],
					[
						{
							serverCertificateHashes: [
								{ algorithm: "sha-256", value: new Uint8Array(31) },
							],
						},
						/exactly 32 bytes, got 31/,
						"TypeError",
					],
					[
						{ serverCertificateHashes: pin, certHashBase64: "AAAA" },
						/serverCertificateHashes and certHashBase64 are mutually exclusive/,
						"TypeError",
					],
					[
						{ serverCertificateHashes: pin, caPem: "pem" },
						/serverCertificateHashes and caPem are mutually exclusive/,
						"TypeError",
					],
					[
						{ certHashBase64: "AAAA", caPem: "pem" },
						/certHashBase64 and caPem are mutually exclusive/,
						"TypeError",
					],
				];
			for (const [opts, message, strictName] of cases) {
				await expect(dial(relay, 4472, 5573, opts)).rejects.toMatchObject({
					code:
						strictName === "NotSupportedError"
							? E_UNSUPPORTED_ARGUMENT
							: E_INVALID_ARGUMENT,
					message: expect.stringMatching(message),
				});
				await expect(
					dial(relay, 4472, 5573, { ...opts, strictW3CErrors: true }),
				).rejects.toMatchObject({ name: strictName });
				expect(packets).toBe(0);
			}
		});
	});
});
