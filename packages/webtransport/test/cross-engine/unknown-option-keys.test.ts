/**
 * Unknown option keys are refused with `E_INVALID_ARGUMENT: unknown option
 * "<path>"` at every entry point of both engines, so a misspelled option can
 * never be silently ignored. The W3C constructors are the exception: they
 * ignore unknown keys as a W3C dictionary does.
 */

import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
	connect,
	createServer,
	E_INVALID_ARGUMENT,
	exportTicketVault,
	importTicketVault,
	type ServerOptions,
	WebTransport,
	WebTransportError,
	type WebTransportServer,
} from "../../src/index.js";
import { createServer as createPortableServer } from "../../src/portable.js";
import { validateStreamSinkOptions } from "../../src/sink/sink.js";
import {
	connectWasm,
	createUnifiedClient,
	createWasmServer,
	MemoryTicketStoreHost,
	normalizeWasmEndpointOptions,
	serveOverUdp,
	type WasmEndpointOptions,
	type WasmLimitsOptions,
	type WasmRateLimitOptions,
	WasmWebTransport,
} from "../../src/wasm/api.js";
import type { WasmModule } from "../../src/wasm/endpoint/endpoint.js";
import { validateWasmWebTransportOptions } from "../../src/wasm/facade/wasm-webtransport.js";
import { createServer as createWasmPlugServer } from "../../src/wasm/server/wasm-create-server.js";
import { InMemoryRelay } from "../../src/wasm/transport/wasm-relay.js";
import { generateLocalhostCert } from "../helpers/certs.js";
import { withTimeout } from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

const cert = generateLocalhostCert();
if (!cert) throw new Error("failed to generate the test certificate");
afterAll(() => cert.cleanup());
const tls = { certPem: cert.certPem, keyPem: cert.keyPem };
const sniEntry = { serverName: "a.example", ...tls };

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as WasmModule);
// Every wasm case below is refused before the module is touched.
const noWasm = {} as WasmModule;

async function expectUnknownKey(
	call: () => unknown,
	path: string,
): Promise<WebTransportError> {
	let caught: unknown;
	try {
		await call();
	} catch (error) {
		caught = error;
	}
	expect(caught).toBeInstanceOf(WebTransportError);
	const error = caught as WebTransportError;
	expect(error.code).toBe(E_INVALID_ARGUMENT);
	expect(error.message).toBe(`E_INVALID_ARGUMENT: unknown option "${path}"`);
	return error;
}

// Options are typed loosely on purpose: the cases pass keys the types forbid.
const loose = <T>(value: unknown): T => value as T;

const serverBase = (extra: Record<string, unknown> = {}): ServerOptions =>
	loose({ port: 0, host: "127.0.0.1", tls, onSession: () => {}, ...extra });

describe("native createServer", () => {
	const cases: Array<[string, ServerOptions]> = [
		["bogus", serverBase({ bogus: 1 })],
		["bogusUndefined", serverBase({ bogusUndefined: undefined })],
		["tls.bogus", serverBase({ tls: { ...tls, bogus: 1 } })],
		[
			"tls.sni[0].bogus",
			serverBase({ tls: { ...tls, sni: [{ ...sniEntry, bogus: 1 }] } }),
		],
		["limits.maxSesions", serverBase({ limits: { maxSesions: 10 } })],
		["rateLimits.bogus", serverBase({ rateLimits: { bogus: 1 } })],
		// The addon's legacy alias of handshakesBurst is not an option.
		[
			"rateLimits.handshakesBurstTokens",
			serverBase({ rateLimits: { handshakesBurstTokens: 10 } }),
		],
		["egressPacer.bogus", serverBase({ egressPacer: { pps: 1000, bogus: 1 } })],
		[
			"quicLb.bogus",
			serverBase({ quicLb: { serverId: [7], nonceLen: 8, bogus: 1 } }),
		],
		[
			"reusePortSteering.bogus",
			serverBase({
				reusePort: true,
				port: 4999,
				quicLb: { serverId: [7], nonceLen: 8 },
				reusePortSteering: {
					sockArrayPinPath: "/sys/fs/bpf/x",
					key: 0,
					bogus: 1,
				},
			}),
		],
	];
	for (const [path, opts] of cases) {
		test(`refuses ${path}`, async () => {
			await expectUnknownKey(() => createServer(opts), path);
		});
	}
});

describe("native server TLS updates", () => {
	let server: WebTransportServer;
	let baseline: ReturnType<WebTransportServer["tlsSnapshot"]>;
	beforeAll(() => {
		server = createServer(serverBase());
		baseline = structuredClone(server.tlsSnapshot());
	});
	afterAll(() => server.close());

	test("updateTls refuses an unknown key", async () => {
		await expectUnknownKey(
			() => server.updateTls(loose({ unknownSniPolicy: "reject", bogus: 1 })),
			"bogus",
		);
	});
	test("updateTls refuses an unknown key in an SNI entry", async () => {
		await expectUnknownKey(
			() => server.updateTls(loose({ sniUpsert: [{ ...sniEntry, bogus: 1 }] })),
			"sniUpsert[0].bogus",
		);
		await expectUnknownKey(
			() => server.updateTls(loose({ sni: [{ ...sniEntry, bogus: 1 }] })),
			"sni[0].bogus",
		);
	});
	test("updateCert, upsertSniCert and replaceSniCerts refuse unknown keys", async () => {
		await expectUnknownKey(
			() => server.updateCert(loose({ ...tls, bogus: 1 })),
			"bogus",
		);
		await expectUnknownKey(
			() => server.upsertSniCert(loose({ ...sniEntry, bogus: 1 })),
			"bogus",
		);
		await expectUnknownKey(
			() => server.replaceSniCerts(loose([{ ...sniEntry, bogus: 1 }])),
			"sni[0].bogus",
		);
	});
	test("the refused updates changed nothing", () => {
		expect(server.tlsSnapshot()).toEqual(baseline);
	});
});

describe("native connect", () => {
	const url = "https://127.0.0.1:4999";
	const cases: Array<[string, Record<string, unknown>]> = [
		["bogus", { bogus: 1 }],
		["datagramsReadableType", { datagramsReadableType: "bytes" }],
		["tls.bogus", { tls: { insecureSkipVerify: true, bogus: 1 } }],
		["limits.idleTimeout", { limits: { idleTimeout: 1000 } }],
		[
			"serverCertificateHashes[0].valueBase64",
			{
				serverCertificateHashes: [
					{ algorithm: "sha-256", value: new Uint8Array(32), valueBase64: "x" },
				],
			},
		],
	];
	for (const [path, opts] of cases) {
		test(`refuses ${path}`, async () => {
			await expectUnknownKey(() => connect(url, loose(opts)), path);
		});
	}

	test("the 0.3.0 pin shape gets the refusal CHANGELOG quotes", async () => {
		const error = await expectUnknownKey(
			() =>
				connect(
					url,
					loose({
						serverCertificateHashes: [
							{ algorithm: "sha-256", valueBase64: "AAAA" },
						],
					}),
				),
			"serverCertificateHashes[0].valueBase64",
		);
		const changelog = readFileSync(
			join(import.meta.dir, "..", "..", "..", "..", "CHANGELOG.md"),
			"utf8",
		).replace(/\s+/g, " ");
		expect(changelog).toContain(`The old shape throws \`${error.message}\``);
	});

	test("strictW3CErrors gives the refusal its browser name", async () => {
		const error = await expectUnknownKey(
			() => connect(url, loose({ strictW3CErrors: true, bogus: 1 })),
			"bogus",
		);
		expect(error.name).toBe("TypeError");
	});

	test("exportTicketVault and importTicketVault refuse unknown keys", async () => {
		await expectUnknownKey(
			() => exportTicketVault(loose({ tls: { bogus: 1 } })),
			"tls.bogus",
		);
		await expectUnknownKey(
			() => importTicketVault("token", loose({ bogus: 1 })),
			"bogus",
		);
	});
});

describe("new WebTransport() ignores unknown keys", () => {
	let server: WebTransportServer;
	beforeAll(() => {
		server = createServer(serverBase());
	});
	afterAll(() => server.close());

	test("at the top level and inside tls and limits", async () => {
		const wt = new WebTransport(
			`https://127.0.0.1:${server.address.port}`,
			loose({
				bogus: 1,
				protocols: ["x"],
				tls: { insecureSkipVerify: true, bogus: 1 },
				limits: { bogus: 1 },
			}),
		);
		try {
			await withTimeout(wt.ready, 5000, "W3C constructor with unknown keys");
		} finally {
			wt.close();
			await withTimeout(
				wt.closed.catch(() => {}),
				5000,
				"W3C close",
			);
		}
	});
});

describe("native stream sink options", () => {
	test("refuse unknown keys with the sink's own code", () => {
		expect(() => validateStreamSinkOptions({ ringbytes: 4096 })).toThrow(
			'E_SINK_BAD_OPTIONS: unknown option "ringbytes"',
		);
		expect(() =>
			validateStreamSinkOptions({
				framing: {
					headerBytes: 4,
					lengthOffset: 0,
					lengthWidth: 4,
					maxFrameBytes: 1024,
					bogus: 1,
				},
			}),
		).toThrow('E_SINK_BAD_OPTIONS: unknown option "framing.bogus"');
	});
});

describe("wasm endpoint options", () => {
	const relay = new InMemoryRelay();

	const cases: Array<[string, Record<string, unknown>]> = [
		["bogus", { bogus: 1 }],
		["limits.maxSesions", { limits: { maxSesions: 10 } }],
		// The native-only per-prefix handshake burst has no wasm counterpart.
		[
			"rateLimits.handshakesBurstPerPrefix",
			{ rateLimits: { handshakesBurstPerPrefix: 10 } },
		],
		[
			"rateLimits.handshakesBurstTokens",
			{ rateLimits: { handshakesBurstTokens: 10 } },
		],
		["streamReceiveWindow", { streamReceiveWindow: 1 }],
		// Native-only: the wasm engine has no keep-alive option
		// (docs/PARITY_MATRIX.md), so it must not ignore one.
		["limits.keepAliveIntervalMs", { limits: { keepAliveIntervalMs: 1000 } }],
		["keepAliveIntervalMs", { keepAliveIntervalMs: 1000 }],
	];
	for (const [path, opts] of cases) {
		test(`normalizeWasmEndpointOptions refuses ${path}`, async () => {
			await expectUnknownKey(
				() => normalizeWasmEndpointOptions(loose(opts)),
				path,
			);
		});
		test(`createWasmServer refuses ${path}`, async () => {
			await expectUnknownKey(
				() =>
					createWasmServer(
						noWasm,
						relay.a,
						() => {},
						undefined,
						undefined,
						loose(opts),
					),
				path,
			);
		});
		// Client validation stops at the unsupported parent before inspecting keys.
		const clientPath = path.startsWith("rateLimits.") ? "rateLimits" : path;
		const label =
			clientPath === path ? path : `rateLimits before validating ${path}`;
		test(`connectWasm refuses ${label}`, async () => {
			await expectUnknownKey(
				() =>
					connectWasm(
						noWasm,
						relay.a,
						"localhost",
						undefined,
						undefined,
						loose(opts),
					),
				clientPath,
			);
		});
		test(`serveOverUdp refuses ${path}`, async () => {
			await expectUnknownKey(
				() =>
					serveOverUdp(
						noWasm,
						async () => relay.a,
						loose({ localPort: 4433, onSession: () => {}, ...opts }),
					),
				path,
			);
		});
		test(`wasm createServer refuses ${path}`, async () => {
			await expectUnknownKey(
				() =>
					createWasmPlugServer(
						loose({
							port: 4433,
							tls: { allowSelfSigned: true },
							wasm: noWasm,
							bind: async () => relay.a,
							onSession: () => {},
							...opts,
						}),
					),
				path,
			);
		});
	}

	// Rate limits are server-side admission control on both engines; native
	// connect() refuses the key, so a wasm client must not accept it and
	// silently ignore it.
	for (const rateLimits of [{ handshakesPerSec: 1 }, {}, undefined]) {
		test(`connectWasm refuses rateLimits ${JSON.stringify(rateLimits) ?? "undefined"} as native connect does`, async () => {
			await expectUnknownKey(
				() =>
					connectWasm(
						noWasm,
						relay.a,
						"localhost",
						undefined,
						undefined,
						loose({ rateLimits }),
					),
				"rateLimits",
			);
			await expectUnknownKey(
				() =>
					createUnifiedClient(
						loose({
							kind: "wasm",
							wasm: noWasm,
							udp: relay.a,
							authority: "localhost",
							rateLimits,
						}),
					),
				"rateLimits",
			);
		});
	}

	test("connectWasm refuses an unknown serverCertificateHashes entry key", async () => {
		await expectUnknownKey(
			() =>
				connectWasm(
					noWasm,
					relay.a,
					"localhost",
					undefined,
					undefined,
					loose({
						serverCertificateHashes: [
							{
								algorithm: "sha-256",
								value: new Uint8Array(32),
								valueBase64: "x",
							},
						],
					}),
				),
			"serverCertificateHashes[0].valueBase64",
		);
	});

	test("connectWasm keeps its client keys and refuses others", async () => {
		await expectUnknownKey(
			() =>
				connectWasm(
					noWasm,
					relay.a,
					"localhost",
					undefined,
					undefined,
					loose({ certHashBase64: "x", allowPooling: false, certHash: "x" }),
				),
			"certHash",
		);
	});

	test("createUnifiedClient refuses unknown keys on both kinds", async () => {
		await expectUnknownKey(
			() =>
				createUnifiedClient(
					loose({
						kind: "wasm",
						wasm: noWasm,
						udp: relay.a,
						authority: "localhost",
						bogus: 1,
					}),
				),
			"bogus",
		);
		await expectUnknownKey(
			() =>
				createUnifiedClient(
					loose({
						kind: "wasm",
						wasm: noWasm,
						udp: relay.a,
						authority: "localhost",
						limits: { bogus: 1 },
					}),
				),
			"limits.bogus",
		);
		await expectUnknownKey(
			() =>
				createUnifiedClient(
					loose({ kind: "native", create: () => {}, bogus: 1 }),
				),
			"bogus",
		);
	});

	test("wasm createServer refuses unknown tls keys", async () => {
		const base = {
			port: 4433,
			wasm: noWasm,
			bind: async () => relay.a,
			onSession: () => {},
		};
		await expectUnknownKey(
			() =>
				createWasmPlugServer(
					loose({ ...base, tls: { allowSelfSigned: true, bogus: 1 } }),
				),
			"tls.bogus",
		);
		await expectUnknownKey(
			() =>
				createWasmPlugServer(
					loose({
						...base,
						tls: { allowSelfSigned: true, sni: [{ ...sniEntry, bogus: 1 }] },
					}),
				),
			"tls.sni[0].bogus",
		);
	});

	// Independent inventory in TEST_CONTRACTS_RUNTIME.md. Required<> makes a
	// new optional field a compile failure until it has a concrete control.
	const limits = {
		maxSessions: 11,
		maxHandshakesInFlight: 7,
		maxStreamsPerSessionBidi: 13,
		maxStreamsPerSessionUni: 17,
		maxStreamsGlobal: 73,
		maxDatagramSize: 1100,
		maxQueuedBytesGlobal: 8388608,
		maxQueuedBytesPerSession: 1048576,
		maxQueuedBytesPerStream: 131072,
		backpressureTimeoutMs: 1200,
		handshakeTimeoutMs: 3500,
		idleTimeoutMs: 56000,
		streamIdleWarningMs: 18000,
	} satisfies Required<WasmLimitsOptions>;
	const rates = {
		handshakesPerSec: 3,
		handshakesBurst: 5,
		streamOpensPerSec: 7,
		streamOpensBurst: 11,
		datagramsIngressPerSec: 13,
		datagramsIngressBurst: 17,
	} satisfies WasmRateLimitOptions;
	const aliases = {
		streamsPerSec: 7,
		streamsBurst: 11,
		datagramsPerSec: 13,
		datagramsBurst: 17,
	} satisfies WasmRateLimitOptions;
	// Duplicate aliases are illegal together. Combine only for checking
	// completeness and generating misspellings, never as valid input.
	const rateKeys = {
		...rates,
		...aliases,
	} satisfies Required<WasmRateLimitOptions>;
	const endpoint = {
		limits,
		rateLimits: rates,
		wtMaxSessions: 4,
		enable0Rtt: true,
		shareProcess0RttTicketStore: false,
		qpackMaxTableCapacity: 2048,
		qpackBlockedStreams: 9,
		enableDynamicQpack: true,
		ticketStore: new MemoryTicketStoreHost(),
		congestionControl: "throughput",
		log: () => {},
		debug: true,
	} satisfies Required<WasmEndpointOptions>;

	test("every documented endpoint key is accepted and normalizes to the wire inventory", () => {
		const expected = {
			limits: { ...limits },
			rateLimits: { ...rates },
			wtMaxSessions: 4,
			enable0Rtt: true,
			shareProcess0RttTicketStore: false,
			qpackMaxTableCapacity: 2048,
			qpackBlockedStreams: 9,
			enableDynamicQpack: true,
			congestionControl: "throughput",
		} as const;
		expect(normalizeWasmEndpointOptions(endpoint)).toStrictEqual(expected);
		expect(
			normalizeWasmEndpointOptions({
				...endpoint,
				rateLimits: { handshakesPerSec: 3, handshakesBurst: 5, ...aliases },
			}),
		).toStrictEqual(expected);
	});

	for (const [prefix, inventory] of [
		["", endpoint],
		["limits", limits],
		["rateLimits", rateKeys],
	] as const) {
		for (const key of Object.keys(inventory)) {
			const typo = `${key}x`;
			const path = prefix ? `${prefix}.${typo}` : typo;
			test(`endpoint inventory refuses undefined misspelling ${path}`, async () => {
				const extra = { [typo]: undefined };
				const options = prefix ? { [prefix]: extra } : extra;
				await expectUnknownKey(
					() => normalizeWasmEndpointOptions(options),
					path,
				);
			});
		}
	}

	test("explicitly disabled options and undefined hosts remain valid", () => {
		expect(() =>
			normalizeWasmEndpointOptions({
				limits: { maxSessions: 10, idleTimeoutMs: 60_000 },
				rateLimits: { streamOpensPerSec: 10, streamOpensBurst: 20 },
				wtMaxSessions: 2,
				enable0Rtt: false,
				shareProcess0RttTicketStore: false,
				qpackMaxTableCapacity: 0,
				qpackBlockedStreams: 0,
				enableDynamicQpack: false,
				ticketStore: undefined,
				congestionControl: "default",
				log: undefined,
				debug: false,
			}),
		).not.toThrow();
	});
});

describe("portable createServer", () => {
	const base = {
		port: 4433,
		tls: { allowSelfSigned: true },
		wasmModule: noWasm,
		wasmBind: async () => new InMemoryRelay().a,
		onSession: () => {},
	};
	const cases: Array<[string, Record<string, unknown>]> = [
		["bogus", { bogus: 1 }],
		["tls.bogus", { tls: { allowSelfSigned: true, bogus: 1 } }],
		["limits.maxSessions", { limits: { maxSessions: 10 } }],
		["wasmOptions.bogus", { wasmOptions: { bogus: 1 } }],
		// Connect-time options: a wasm server session is already connected.
		[
			"wasmOptions.congestionControl",
			{ wasmOptions: { congestionControl: "throughput" } },
		],
		["wasmOptions.allowPooling", { wasmOptions: { allowPooling: true } }],
	];
	for (const backend of ["native", "wasm"] as const) {
		for (const [path, opts] of cases) {
			test(`refuses ${path} on ${backend}`, async () => {
				await expectUnknownKey(
					() => createPortableServer(loose({ ...base, backend, ...opts })),
					path,
				);
			});
		}
	}
});

describe.skipIf(!wasmAvailable)("wasm server TLS updates", () => {
	test("updateTls, updateCert and upsertSniCert refuse unknown keys", async () => {
		const relay = new InMemoryRelay();
		const server = await createWasmPlugServer({
			host: "127.0.0.1",
			port: 4471,
			tls: { allowSelfSigned: true },
			wasm,
			bind: async () => relay.endpoint({ address: "127.0.0.1", port: 4471 }),
			onSession: () => {},
		});
		try {
			const baseline = structuredClone(server.tlsSnapshot());
			await expectUnknownKey(
				() => server.updateTls(loose({ unknownSniPolicy: "reject", bogus: 1 })),
				"bogus",
			);
			await expectUnknownKey(
				() =>
					server.updateTls(loose({ sniUpsert: [{ ...sniEntry, bogus: 1 }] })),
				"sniUpsert[0].bogus",
			);
			await expectUnknownKey(
				() => server.updateCert(loose({ ...tls, bogus: 1 })),
				"bogus",
			);
			await expectUnknownKey(
				() => server.upsertSniCert(loose({ ...sniEntry, bogus: 1 })),
				"bogus",
			);
			await expectUnknownKey(
				() => server.replaceSniCerts(loose([{ ...sniEntry, bogus: 1 }])),
				"sni[0].bogus",
			);
			expect(server.tlsSnapshot()).toEqual(baseline);
		} finally {
			await server.close();
		}
	});
});

describe.skipIf(!wasmAvailable)(
	"new WasmWebTransport() ignores unknown keys",
	() => {
		test("validateWasmWebTransportOptions and the constructor accept them", async () => {
			expect(() =>
				validateWasmWebTransportOptions(loose({ bogus: 1, protocols: ["x"] })),
			).not.toThrow();
			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: 4472 };
			const clientAddr = { address: "127.0.0.1", port: 5472 };
			const server = createWasmServer(
				wasm,
				relay.endpoint(serverAddr),
				() => {},
				"127.0.0.1:4472",
				"127.0.0.1:5472",
			);
			try {
				const { session, manager } = await connectWasm(
					wasm,
					relay.endpoint(clientAddr),
					"localhost",
					"127.0.0.1:5472",
					"127.0.0.1:4472",
				);
				const wt = new WasmWebTransport(session, loose({ bogus: 1 }));
				await withTimeout(wt.ready, 5000, "wasm W3C facade ready");
				wt.close();
				await manager.close();
			} finally {
				await server.close();
			}
		});
	},
);
