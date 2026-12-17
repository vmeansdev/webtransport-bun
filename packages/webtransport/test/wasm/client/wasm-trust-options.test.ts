import { createHash } from "node:crypto";
import * as pool from "../../../src/wasm/client/wasm-endpoint-pool.js";
import { afterEach, describe, expect, spyOn, test } from "bun:test";
import {
	E_INVALID_ARGUMENT,
	E_TLS,
	WebTransportError,
} from "../../../src/shared/errors.js";
import {
	connectWasm,
	connectWasmUnified,
	createUnifiedClient,
	normalizeWasmEndpointOptions,
	validateWasmConnectOptions,
	type WasmConnectOptions,
} from "../../../src/wasm/api.js";
import type {
	WasmModule,
	WasmSessionEvents,
} from "../../../src/wasm/endpoint/endpoint.js";
import { WasmEndpoint } from "../../../src/wasm/endpoint/endpoint.js";
import { makeManagedEndpoint } from "../../../src/wasm/manager/manager-ops.js";
import { createServer as createWasmServer } from "../../../src/wasm/server/wasm-create-server.js";
import type { UdpTransport } from "../../../src/wasm/transport/wasm-relay.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import { withTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const WAIT_MS = 5000;
const TRUST_KEYS = ["certHashBase64", "caPem"] as const;
const UNUSABLE: Array<[string, unknown]> = [
	['""', ""],
	["blank", "  \n"],
	["null", null],
	["a number", 5],
	["bytes", new Uint8Array([1, 2, 3])],
];

function refusal(fn: () => unknown): WebTransportError {
	try {
		fn();
	} catch (error) {
		return error as WebTransportError;
	}
	throw new Error("expected a refusal");
}

const stubUdp: UdpTransport = {
	send: () => {},
	onPacket: () => {},
	close: () => {},
};

/** Just enough engine to construct and close an endpoint, recording which constructor ran. */
function recordingWasm(endpointError?: string) {
	const calls: string[] = [];
	const supplied: unknown[] = [];
	const wasm = {
		wt_new_endpoint_with_options: () => {
			calls.push("accept-any");
			return JSON.stringify(
				endpointError ? { error: endpointError } : { eid: 1 },
			);
		},
		wt_new_client_with_options: (json: string) => {
			supplied.push(JSON.parse(json));
			const { caPem } = JSON.parse(json) as { caPem?: string };
			calls.push(caPem === undefined ? "pinned" : "ca");
			return JSON.stringify({ eid: 2 });
		},
		wt_poll_transmits: () => new Uint8Array(0),
		wt_poll_event: () => undefined,
		wt_next_timeout_ms: () => -1,
		wt_close_all: () => {},
		wt_close_endpoint: () => {},
		wt_free_endpoint: () => {},
	} as unknown as WasmModule;
	return { wasm, calls, supplied };
}

describe("wasm client trust options", () => {
	for (const key of TRUST_KEYS) {
		for (const [label, value] of UNUSABLE) {
			test(`${key} ${label} is refused with E_INVALID_ARGUMENT naming the key`, () => {
				const error = refusal(() =>
					validateWasmConnectOptions({ [key]: value } as WasmConnectOptions),
				);
				expect(error).toBeInstanceOf(WebTransportError);
				expect(error.code).toBe(E_INVALID_ARGUMENT);
				expect(error.message, "exact invalid trust key").toMatch(
					new RegExp(`\\b${key}\\b`),
				);
			});
		}
	}

	test("an omitted or undefined trust option is still accepted", () => {
		expect(validateWasmConnectOptions({}).certHashBase64).toBeUndefined();
		expect(
			validateWasmConnectOptions({
				certHashBase64: undefined,
				caPem: undefined,
			}).certHashBase64,
		).toBeUndefined();
	});

	test("the endpoint trust path follows presence, not truthiness", () => {
		const build = (trust: { certHashesBase64?: string; caPem?: string }) => {
			const { wasm, calls, supplied } = recordingWasm();
			makeManagedEndpoint({
				wasm,
				udp: stubUdp,
				isServer: false,
				addr: "127.0.0.1:0",
				peerAddr: "127.0.0.1:4433",
				options: normalizeWasmEndpointOptions(),
				events: {} as WasmSessionEvents,
				...trust,
			}).close();
			if (trust.certHashesBase64 !== undefined)
				expect(supplied, "forward exact pin").toEqual([
					expect.objectContaining({ certHashesBase64: trust.certHashesBase64 }),
				]);
			if (trust.caPem !== undefined)
				expect(supplied, "forward exact CA").toEqual([
					expect.objectContaining({ caPem: trust.caPem }),
				]);
			return calls;
		};
		expect(build({})).toEqual(["accept-any"]);
		expect(build({ certHashesBase64: "" })).toEqual(["pinned"]);
		expect(build({ caPem: "" })).toEqual(["ca"]);
	});

	test("a build without an accept-any client refuses with WebTransportError E_TLS", () => {
		const { wasm } = recordingWasm(
			"E_TLS: no certificate pin or CA configured, and this build has no accept-any client",
		);
		const error = refusal(() =>
			WasmEndpoint.create(
				wasm,
				stubUdp,
				false,
				"127.0.0.1:0",
				"127.0.0.1:4433",
			),
		);
		expect(error).toBeInstanceOf(WebTransportError);
		expect(error.code).toBe(E_TLS);
		expect(error.message).toStartWith("E_TLS: no certificate pin or CA");
	});
});

describe.skipIf(!wasmAvailable)(
	"wasm client trust options against a server",
	() => {
		const cleanup: Array<() => unknown> = [];
		afterEach(async () => {
			for (const close of cleanup.splice(0).reverse()) {
				await withTimeout(Promise.resolve(close()), WAIT_MS, "cleanup");
			}
		});

		let nextPort = 41000;
		async function selfSignedServer() {
			const wasm = await loadWasmModule();
			const relay = new InMemoryRelay();
			const addr = { address: "127.0.0.1", port: nextPort++ };
			const sessions: unknown[] = [];
			const server = await createWasmServer({
				host: addr.address,
				port: addr.port,
				tls: { allowSelfSigned: true },
				wasm,
				bind: async () => relay.endpoint(addr),
				onSession: (session) => {
					sessions.push(session);
				},
			});
			cleanup.push(() => server.close());
			const local = () => ({ address: "127.0.0.1", port: nextPort++ });
			let packets = 0;
			const clientUdp = (from: ReturnType<typeof local>): UdpTransport => {
				const udp = relay.endpoint(from);
				return {
					...udp,
					send(data, dest) {
						packets++;
						udp.send(data, dest);
					},
				};
			};
			const dial = async (opts: Record<string, unknown>) => {
				const from = local();
				const { session, manager } = await withTimeout(
					connectWasm(
						wasm,
						clientUdp(from),
						"localhost",
						`${from.address}:${from.port}`,
						`${addr.address}:${addr.port}`,
						{ limits: { handshakeTimeoutMs: 2000 }, ...opts },
					),
					WAIT_MS,
					"wasm connect",
				);
				cleanup.push(() => manager.close());
				await withTimeout(session.ready, WAIT_MS, "session ready");
				return session;
			};
			const dialUnified = async (opts: Record<string, unknown>) => {
				const from = local();
				const { transport, manager } = await withTimeout(
					createUnifiedClient({
						kind: "wasm",
						wasm,
						udp: clientUdp(from),
						authority: "localhost",
						addr: `${from.address}:${from.port}`,
						peerAddr: `${addr.address}:${addr.port}`,
						...opts,
					}),
					WAIT_MS,
					"unified connect",
				);
				cleanup.push(() => manager.close());
				return transport;
			};
			return {
				server,
				sessions,
				dial,
				dialUnified,
				packetCount: () => packets,
			};
		}

		test('"" and null trust material never dial, on connectWasm and createUnifiedClient', async () => {
			const { sessions, dial, dialUnified, packetCount } =
				await selfSignedServer();
			for (const key of TRUST_KEYS) {
				for (const value of ["", null]) {
					for (const connect of [dial, dialUnified]) {
						const failure = await connect({ [key]: value }).then(
							() => null,
							(error: WebTransportError) => error,
						);
						expect(failure?.code).toBe(E_INVALID_ARGUMENT);
						expect(failure?.message, "exact rejected trust key").toMatch(
							new RegExp(`\\b${key}\\b`),
						);
					}
				}
			}
			expect(packetCount()).toBe(0);
			expect(sessions).toHaveLength(0);
		});

		test("the right pin connects, a wrong pin is E_TLS, and omitting trust still accepts any certificate in this dev build", async () => {
			const { server, sessions, dial } = await selfSignedServer();
			await dial({ certHashBase64: server.certHashBase64 });
			expect(sessions).toHaveLength(1);

			const wrongPin = btoa(String.fromCharCode(...new Uint8Array(32).fill(7)));
			await expect(dial({ certHashBase64: wrongPin })).rejects.toMatchObject({
				code: E_TLS,
			});

			expect(sessions).toHaveLength(1);
			await dial({});
			expect(sessions).toHaveLength(2);
		});
	},
);

import { WasmTransportManager } from "../../../src/wasm/manager/manager.js";

describe("WASM connection configuration snapshot", () => {
	test("hash entries and limits are validated and consumed once", () => {
		let values = 0,
			algorithms = 0,
			limits = 0;
		const result = validateWasmConnectOptions({
			limits: {
				get maxSessions() {
					return ++limits === 1 ? 7 : -1;
				},
			},
			serverCertificateHashes: [
				{
					get algorithm() {
						algorithms++;
						return "sha-256" as const;
					},
					get value() {
						return new Uint8Array(32).fill(++values);
					},
				},
			],
		});
		expect(result.normalized.limits.maxSessions).toBe(7);
		expect(result.certHashBase64).toBe(
			"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=",
		);
		expect([values, algorithms, limits]).toEqual([1, 1, 1]);
	});
	test("hidden pins still preclude pooling and unknown own keys are rejected", () => {
		expect(
			refusal(() =>
				validateWasmConnectOptions(
					Object.defineProperty({ allowPooling: true }, "certHashBase64", {
						value: "AA==",
					}),
				),
			).code,
		).toBe("E_UNSUPPORTED_ARGUMENT");
		expect(
			refusal(() =>
				validateWasmConnectOptions({
					["__proto__"]: undefined,
				} as WasmConnectOptions),
			).code,
		).toBe(E_INVALID_ARGUMENT);
	});
	for (const path of ["direct", "wrapper", "selector"]) {
		test(`${path} rejects pooled pins before acquiring the transport`, async () => {
			const { wasm, calls } = recordingWasm();
			let pooling = 0,
				strict = 0;
			const input = {
				get allowPooling() {
					return ++pooling === 1;
				},
				get strictW3CErrors() {
					return ++strict === 1;
				},
				certHashBase64: "AA==",
			};
			const pending =
				path === "selector"
					? createUnifiedClient(
							Object.defineProperties(
								{
									kind: "wasm" as const,
									wasm,
									udp: stubUdp,
									authority: "example.org",
								},
								Object.getOwnPropertyDescriptors(input),
							),
						)
					: path === "direct"
						? connectWasm(
								wasm,
								stubUdp,
								"example.org",
								undefined,
								undefined,
								input,
							)
						: connectWasmUnified(
								wasm,
								stubUdp,
								"example.org",
								undefined,
								undefined,
								input,
							);
			await expect(
				withTimeout<unknown>(pending, WAIT_MS, "pin refusal"),
			).rejects.toMatchObject({
				name: "NotSupportedError",
				code: "E_UNSUPPORTED_ARGUMENT",
			});
			expect([pooling, strict]).toEqual([1, 1]);
			expect(calls).toEqual([]);
		});
	}
	test("the manager receives the CA used to compute its key", async () => {
		const { wasm } = recordingWasm();
		let reads = 0;
		let ca = "original";
		const options = {
			allowPooling: true,
			get caPem() {
				reads++;
				return ca;
			},
		};
		const stop = new Error("stop before opening endpoint");
		const key = spyOn(pool, "wasmPoolKey");
		const create = spyOn(WasmTransportManager, "create").mockImplementation(
			() => {
				throw stop;
			},
		);
		try {
			const pending = connectWasm(
				wasm,
				stubUdp,
				"example.org",
				undefined,
				undefined,
				options,
			);
			ca = "changed";
			await expect(
				withTimeout(pending, WAIT_MS, "CA fingerprint"),
			).rejects.toThrow("stop before opening endpoint");
			expect(create).toHaveBeenCalledTimes(1);
			const args = create.mock.calls[0]!;
			expect(args[0]).toBe(wasm);
			expect(args[1]).toBe(stubUdp);
			expect(args[9]).toBe("original");
			expect(reads).toBe(1);
			expect(
				key.mock.calls.map(([input]) => input.tlsFingerprint),
				"pool key uses initial CA digest",
			).toEqual([
				`ca:${createHash("sha256").update("original").digest("hex")}`,
			]);
		} finally {
			create.mockRestore();
			key.mockRestore();
		}
	});
});
