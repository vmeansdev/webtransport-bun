/**
 * Boolean options, QPACK settings and stream error codes are refused when out
 * of type or range instead of being coerced, clamped or wrapped: on both
 * engines and `/portable`, `E_INVALID_ARGUMENT` names the option.
 */

import { afterAll, describe, expect, test } from "bun:test";
import {
	connectWasm,
	createUnifiedClient,
	createWasmServer,
	normalizeWasmEndpointOptions,
	serveOverUdp,
} from "../../src/wasm/api.js";
import type { WasmModule } from "../../src/wasm/endpoint/endpoint.js";
import {
	checkStreamErrorCode,
	extractStreamErrorCode,
	teardownStreamErrorCode,
} from "../../src/shared/errors.js";
import {
	connect,
	createServer,
	E_INVALID_ARGUMENT,
	exportTicketVault,
	importTicketVault,
	type ServerOptions,
	SinkReader,
	WebTransportError,
} from "../../src/index.js";
import { createServer as createPortableServer } from "../../src/portable.js";
import { createServer as createWasmPlugServer } from "../../src/wasm/server/wasm-create-server.js";
import { InMemoryRelay } from "../../src/wasm/transport/wasm-relay.js";
import { generateLocalhostCert } from "../helpers/certs.js";

const cert = generateLocalhostCert();
if (!cert) throw new Error("failed to generate the test certificate");
afterAll(() => cert.cleanup());
const tls = { certPem: cert.certPem, keyPem: cert.keyPem };

// Every wasm case below is refused before the module is touched.
const noWasm = {} as WasmModule;
const relay = new InMemoryRelay();
const loose = <T>(value: unknown): T => value as T;
const NOT_BOOLEANS: unknown[] = [1, 0, "no", "true", null, {}];

async function invalid(call: () => unknown): Promise<WebTransportError> {
	let caught: unknown;
	try {
		await call();
	} catch (error) {
		caught = error;
	}
	expect(caught).toBeInstanceOf(WebTransportError);
	const error = caught as WebTransportError;
	expect(error.code).toBe(E_INVALID_ARGUMENT);
	return error;
}

/** `null` is refused as `null`, like any option (null-options.test.ts). */
const refusedAs = (path: string, value: unknown, rule: string) =>
	`E_INVALID_ARGUMENT: ${path} must ${value === null ? "not be null" : rule}`;

async function expectNotBoolean(
	call: (value: unknown) => unknown,
	path: string,
): Promise<void> {
	for (const value of NOT_BOOLEANS) {
		const error = await invalid(() => call(value));
		expect(error.message).toBe(refusedAs(path, value, "be a boolean"));
	}
}

/** Set `path` (dotted) on a copy of `base`. */
function withPath(
	base: Record<string, unknown>,
	path: string,
	value: unknown,
): Record<string, unknown> {
	const [head, ...rest] = path.split(".") as [string, ...string[]];
	if (rest.length === 0) return { ...base, [head]: value };
	return {
		...base,
		[head]: withPath(
			(base[head] as Record<string, unknown>) ?? {},
			rest.join("."),
			value,
		),
	};
}

describe("native createServer booleans", () => {
	const base = { port: 0, host: "127.0.0.1", tls, onSession: () => {} };
	for (const path of [
		"tls.allowSelfSigned",
		"enable0Rtt",
		"allowEarlySession",
		"enableDynamicQpack",
		"reusePort",
		"debug",
	]) {
		test(`refuses a non-boolean ${path}`, async () => {
			await expectNotBoolean(
				(value) =>
					createServer(loose<ServerOptions>(withPath(base, path, value))),
				path,
			);
		});
	}
});

describe("native connect booleans", () => {
	const url = "https://127.0.0.1:1";
	for (const path of [
		"tls.insecureSkipVerify",
		"allowPooling",
		"requireUnreliable",
		"strictW3CErrors",
		"enable0Rtt",
		"enableDynamicQpack",
	]) {
		test(`connect refuses a non-boolean ${path}`, async () => {
			await expectNotBoolean(
				(value) => connect(url, loose(withPath({}, path, value))),
				path,
			);
		});
	}

	test("the ticket-vault functions refuse a non-boolean tls.insecureSkipVerify", async () => {
		await expectNotBoolean(
			(value) =>
				exportTicketVault(loose({ tls: { insecureSkipVerify: value } })),
			"tls.insecureSkipVerify",
		);
		await expectNotBoolean(
			(value) =>
				importTicketVault(
					"token",
					loose({ tls: { insecureSkipVerify: value } }),
				),
			"tls.insecureSkipVerify",
		);
	});

	test("strictW3CErrors gives the refusal its browser name", async () => {
		const error = await invalid(() =>
			connect(url, loose({ strictW3CErrors: true, allowPooling: 1 })),
		);
		expect(error.name).toBe("TypeError");
	});
});

describe("wasm booleans", () => {
	const endpointPaths = [
		"enable0Rtt",
		"shareProcess0RttTicketStore",
		"enableDynamicQpack",
		"debug",
	];

	test("normalizeWasmEndpointOptions keeps a boolean as given", () => {
		const n = normalizeWasmEndpointOptions({
			enable0Rtt: true,
			shareProcess0RttTicketStore: true,
			enableDynamicQpack: false,
		});
		expect(n.enable0Rtt).toBe(true);
		expect(n.shareProcess0RttTicketStore).toBe(true);
		expect(n.enableDynamicQpack).toBe(false);
	});

	for (const path of endpointPaths) {
		test(`every wasm entry point refuses a non-boolean ${path}`, async () => {
			await expectNotBoolean(
				(value) => normalizeWasmEndpointOptions(loose({ [path]: value })),
				path,
			);
			await expectNotBoolean(
				(value) =>
					createWasmServer(
						noWasm,
						relay.a,
						() => {},
						undefined,
						undefined,
						loose({ [path]: value }),
					),
				path,
			);
			await expectNotBoolean(
				(value) =>
					serveOverUdp(
						noWasm,
						async () => relay.a,
						loose({ localPort: 4433, onSession: () => {}, [path]: value }),
					),
				path,
			);
			await expectNotBoolean(
				(value) =>
					createWasmPlugServer(
						loose({
							port: 4433,
							tls: { allowSelfSigned: true },
							wasm: noWasm,
							bind: async () => relay.a,
							onSession: () => {},
							[path]: value,
						}),
					),
				path,
			);
		});
	}

	for (const path of [
		"enable0Rtt",
		"shareProcess0RttTicketStore",
		"enableDynamicQpack",
		"allowPooling",
		"requireUnreliable",
		"strictW3CErrors",
	]) {
		test(`connectWasm and createUnifiedClient refuse a non-boolean ${path}`, async () => {
			await expectNotBoolean(
				(value) =>
					connectWasm(
						noWasm,
						relay.a,
						"localhost",
						undefined,
						undefined,
						loose({ [path]: value }),
					),
				path,
			);
			// The unified client checks the W3C facade options first, with its
			// own validator; the message names the same option.
			await expectNotBoolean(
				(value) =>
					createUnifiedClient(
						loose({
							kind: "wasm",
							wasm: noWasm,
							udp: relay.a,
							authority: "localhost",
							[path]: value,
						}),
					),
				path,
			);
		});
	}

	test("wasm createServer refuses a non-boolean tls.allowSelfSigned", async () => {
		await expectNotBoolean(
			(value) =>
				createWasmPlugServer(
					loose({
						port: 4433,
						tls: { allowSelfSigned: value },
						wasm: noWasm,
						bind: async () => relay.a,
						onSession: () => {},
					}),
				),
			"tls.allowSelfSigned",
		);
	});
});

describe("portable createServer booleans", () => {
	for (const backend of ["native", "wasm"] as const) {
		for (const path of [
			"tls.allowSelfSigned",
			"debug",
			"wasmOptions.strictW3CErrors",
		]) {
			test(`${backend} refuses a non-boolean ${path}`, async () => {
				const base = {
					backend,
					port: 0,
					tls,
					onSession: () => {},
					wasmModule: noWasm,
					wasmBind: async () => relay.a,
				};
				await expectNotBoolean(
					(value) => createPortableServer(loose(withPath(base, path, value))),
					path,
				);
			});
		}
	}
});

describe("server callbacks must be functions", () => {
	const NOT_FUNCTIONS: unknown[] = [5, "f", {}, null, true];
	const servers: Array<[string, (extra: Record<string, unknown>) => unknown]> =
		[
			[
				"root createServer",
				(extra) =>
					createServer(
						loose({
							port: 0,
							host: "127.0.0.1",
							tls,
							onSession: () => {},
							...extra,
						}),
					),
			],
			[
				"wasm createServer",
				(extra) =>
					createWasmPlugServer(
						loose({
							port: 4433,
							tls: { allowSelfSigned: true },
							wasm: noWasm,
							bind: async () => relay.a,
							onSession: () => {},
							...extra,
						}),
					),
			],
			...(["native", "wasm"] as const).map(
				(backend): [string, (extra: Record<string, unknown>) => unknown] => [
					`${backend} portable createServer`,
					(extra) =>
						createPortableServer(
							loose({
								backend,
								port: 0,
								tls,
								onSession: () => {},
								wasmModule: noWasm,
								wasmBind: async () => relay.a,
								...extra,
							}),
						),
				],
			),
		];
	for (const [name, create] of servers) {
		for (const path of ["onSession", "log"]) {
			test(`${name} refuses a ${path} that is not a function`, async () => {
				for (const value of NOT_FUNCTIONS) {
					const error = await invalid(() => create({ [path]: value }));
					expect(error.message).toBe(refusedAs(path, value, "be a function"));
				}
			});
		}
		test(`${name} refuses a missing onSession`, async () => {
			const error = await invalid(() => create({ onSession: undefined }));
			expect(error.message).toBe(
				"E_INVALID_ARGUMENT: onSession must be a function",
			);
		});
	}
});

describe("SinkReader options", () => {
	test("refuse a non-boolean copy with the sink's own code", () => {
		for (const copy of NOT_BOOLEANS) {
			expect(
				() =>
					new SinkReader(
						loose({ dataCapacity: 4096 }),
						new SharedArrayBuffer(8),
						loose({ copy }),
					),
			).toThrow("E_SINK_BAD_OPTIONS: copy must be a boolean");
		}
	});
});

describe("congestionControl is one of the three W3C values on every entry point", () => {
	const BAD = [5, true, {}, [], "bbr"];
	const message = (value: unknown) =>
		`E_INVALID_ARGUMENT: congestionControl must be "default", "throughput", or "low-latency", got "${String(value)}"`;

	test("normalizeWasmEndpointOptions refuses anything else, as native does", async () => {
		for (const value of BAD) {
			const error = await invalid(() =>
				normalizeWasmEndpointOptions(loose({ congestionControl: value })),
			);
			expect(error.message).toBe(message(value));
		}
		expect(
			normalizeWasmEndpointOptions({ congestionControl: "throughput" })
				.congestionControl,
		).toBe("throughput");
	});

	test("the wasm and native servers refuse the same values", async () => {
		for (const value of BAD) {
			const wasmError = await invalid(() =>
				createWasmPlugServer(
					loose({
						port: 4433,
						tls: { allowSelfSigned: true },
						wasm: noWasm,
						bind: async () => relay.a,
						onSession: () => {},
						congestionControl: value,
					}),
				),
			);
			const nativeError = await invalid(() =>
				createServer(
					loose({
						port: 0,
						host: "127.0.0.1",
						tls,
						onSession: () => {},
						congestionControl: value,
					}),
				),
			);
			expect([wasmError.message, nativeError.message]).toEqual([
				message(value),
				message(value),
			]);
		}
	});
});

describe("wasm QPACK settings are refused past their cap, not clamped", () => {
	test("qpackMaxTableCapacity: 0..65536, as on native", async () => {
		expect(
			normalizeWasmEndpointOptions({ qpackMaxTableCapacity: 65536 })
				.qpackMaxTableCapacity,
		).toBe(65536);
		for (const bad of [65537, -1, 1.5, Number.NaN]) {
			const error = await invalid(() =>
				normalizeWasmEndpointOptions({ qpackMaxTableCapacity: bad }),
			);
			expect(error.message).toBe(
				`E_INVALID_ARGUMENT: qpackMaxTableCapacity must be an integer between 0 and 65536, got ${bad}`,
			);
		}
	});

	test("qpackBlockedStreams: 0..128, the wasm engine's cap", async () => {
		expect(
			normalizeWasmEndpointOptions({ qpackBlockedStreams: 128 })
				.qpackBlockedStreams,
		).toBe(128);
		for (const bad of [129, -1, 2.5]) {
			const error = await invalid(() =>
				normalizeWasmEndpointOptions({ qpackBlockedStreams: bad }),
			);
			expect(error.message).toBe(
				`E_INVALID_ARGUMENT: qpackBlockedStreams must be an integer between 0 and 128, got ${bad}`,
			);
		}
	});

	test("native refuses the same capacity with the same message", async () => {
		const error = await invalid(() =>
			createServer({
				port: 0,
				host: "127.0.0.1",
				tls,
				onSession: () => {},
				qpackMaxTableCapacity: 65537,
			}),
		);
		expect(error.message).toBe(
			"E_INVALID_ARGUMENT: qpackMaxTableCapacity must be an integer between 0 and 65536, got 65537",
		);
	});
});

describe("stream error codes", () => {
	const OUT_OF_RANGE = [-1, 1.5, 2 ** 32, Number.NaN, Number.POSITIVE_INFINITY];

	test("an explicit code in 0..2^32-1 is the code", () => {
		expect(extractStreamErrorCode(0)).toBe(0);
		expect(extractStreamErrorCode(2 ** 32 - 1)).toBe(2 ** 32 - 1);
		expect(extractStreamErrorCode({ streamErrorCode: 7 })).toBe(7);
		expect(extractStreamErrorCode({ code: 7 })).toBe(7);
		expect(
			extractStreamErrorCode(
				new WebTransportError("E_STREAM_RESET", "x", { streamErrorCode: 9 }),
			),
		).toBe(9);
		expect(checkStreamErrorCode(undefined)).toBe(0);
	});

	test("a reason without a numeric code still means 0", () => {
		for (const reason of [
			undefined,
			null,
			"boom",
			new Error("boom"),
			{ code: "ECONNRESET" },
			new WebTransportError("E_STREAM_RESET"),
		]) {
			expect(extractStreamErrorCode(reason)).toBe(0);
		}
	});

	test("an explicit code out of range throws instead of wrapping", async () => {
		for (const bad of OUT_OF_RANGE) {
			for (const reason of [bad, { streamErrorCode: bad }, { code: bad }]) {
				const error = await invalid(() => extractStreamErrorCode(reason));
				expect(error.message).toBe(
					`E_INVALID_ARGUMENT: stream error code must be an integer in 0..4294967295, got ${String(bad)}`,
				);
			}
			await invalid(() => checkStreamErrorCode(bad));
		}
	});

	test("the W3C teardown form tears down with 0 and hands back the error", () => {
		expect(teardownStreamErrorCode(5)).toEqual({ code: 5, error: null });
		const { code, error } = teardownStreamErrorCode(-1);
		expect(code).toBe(0);
		expect(error).toBeInstanceOf(WebTransportError);
		expect(error?.code).toBe(E_INVALID_ARGUMENT);
	});
});

describe("createWasmServer positional arguments", () => {
	test("a non-function onSession is E_INVALID_ARGUMENT", async () => {
		for (const onSession of [5, "f", null, {}]) {
			const error = await invalid(() =>
				createWasmServer(noWasm, relay.a, loose(onSession)),
			);
			expect(error.message).toBe(
				`E_INVALID_ARGUMENT: onSession must ${onSession === null ? "not be null" : "be a function"}`,
			);
		}
	});
});
