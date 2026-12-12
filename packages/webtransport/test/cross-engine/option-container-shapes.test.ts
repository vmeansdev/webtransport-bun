/**
 * Every options container (the options object itself and each nested one:
 * `tls`, `limits`, `rateLimits`, `wasmOptions`) must be a plain object on
 * every entry point of both engines. Only `undefined` means "use the
 * default"; arrays, strings, numbers, Maps and functions are refused with
 * `E_INVALID_ARGUMENT: <path> must be an object` and `null` with `<path> must
 * not be null`, never read as omitted (`isPlainOptionsObject`,
 * `src/shared/options/options.ts`).
 */

import { afterAll, describe, expect, test } from "bun:test";
import {
	connectWasm,
	connectWasmUnified,
	createUnifiedClient,
	createWasmServer,
	normalizeWasmEndpointOptions,
	serveOverUdp,
} from "../../src/wasm/api.js";
import type { WasmModule } from "../../src/wasm/endpoint/endpoint.js";
import {
	connect,
	createServer,
	E_INVALID_ARGUMENT,
	WebTransportError,
} from "../../src/index.js";
import { createServer as createPortableServer } from "../../src/portable.js";
import { createServer as createWasmPlugServer } from "../../src/wasm/server/wasm-create-server.js";
import { InMemoryRelay } from "../../src/wasm/transport/wasm-relay.js";
import { generateLocalhostCert } from "../helpers/certs.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

const cert = generateLocalhostCert();
if (!cert) throw new Error("failed to generate the test certificate");
afterAll(() => cert.cleanup());
const tls = { certPem: cert.certPem, keyPem: cert.keyPem };
// Every wasm case is refused before the module is touched.
const noWasm = {} as WasmModule;
const relay = new InMemoryRelay();

const BAD_SHAPES: [string, unknown][] = [
	["null", null],
	["an array", []],
	["a string", "x"],
	["a number", 1],
	["a Map", new Map()],
	["a function", () => ({})],
];

type Call = (container: string, value: unknown) => unknown;

/**
 * Entry points by engine, each with the containers it takes. `container` is
 * the option path; "options" is the options object itself.
 */
const ENTRY_POINTS: {
	engine: "native" | "wasm" | "portable";
	name: string;
	containers: string[];
	call: Call;
}[] = [
	{
		engine: "native",
		name: "createServer",
		containers: ["tls", "limits", "rateLimits"],
		call: (container, value) =>
			createServer({
				port: 0,
				host: "127.0.0.1",
				tls,
				onSession: () => {},
				[container]: value,
			} as never),
	},
	{
		engine: "native",
		name: "connect",
		containers: ["tls", "limits"],
		call: (container, value) =>
			connect("https://127.0.0.1:4999", { [container]: value } as never),
	},
	{
		engine: "wasm",
		name: "createServer",
		containers: ["tls", "limits", "rateLimits"],
		call: (container, value) =>
			createWasmPlugServer({
				port: 4433,
				tls: { allowSelfSigned: true },
				wasm: noWasm,
				bind: async () => relay.a,
				onSession: () => {},
				[container]: value,
			} as never),
	},
	{
		engine: "wasm",
		name: "normalizeWasmEndpointOptions",
		containers: ["options", "limits", "rateLimits"],
		call: (container, value) =>
			normalizeWasmEndpointOptions(
				(container === "options" ? value : { [container]: value }) as never,
			),
	},
	{
		engine: "wasm",
		name: "createWasmServer",
		containers: ["options", "limits", "rateLimits"],
		call: (container, value) =>
			createWasmServer(
				noWasm,
				relay.a,
				() => {},
				undefined,
				undefined,
				(container === "options" ? value : { [container]: value }) as never,
			),
	},
	{
		engine: "wasm",
		name: "connectWasm",
		containers: ["options", "limits"],
		call: (container, value) =>
			connectWasm(
				noWasm,
				relay.a,
				"localhost",
				undefined,
				undefined,
				(container === "options" ? value : { [container]: value }) as never,
			),
	},
	{
		engine: "wasm",
		name: "connectWasmUnified",
		containers: ["options", "limits"],
		call: (container, value) =>
			connectWasmUnified(
				noWasm,
				relay.a,
				"localhost",
				undefined,
				undefined,
				(container === "options" ? value : { [container]: value }) as never,
			),
	},
	{
		engine: "wasm",
		name: "createUnifiedClient",
		containers: ["limits"],
		call: (container, value) =>
			createUnifiedClient({
				kind: "wasm",
				wasm: noWasm,
				udp: relay.a,
				authority: "localhost",
				[container]: value,
			} as never),
	},
	{
		engine: "wasm",
		name: "serveOverUdp",
		containers: ["limits", "rateLimits"],
		call: (container, value) =>
			serveOverUdp(noWasm, async () => relay.a, {
				localPort: 4433,
				onSession: () => {},
				[container]: value,
			} as never),
	},
	...(["native", "wasm"] as const).map((backend) => ({
		engine: "portable" as const,
		name: `/portable createServer (${backend})`,
		containers: ["tls", "limits", "wasmOptions"],
		call: (container: string, value: unknown) =>
			createPortableServer({
				backend,
				host: "127.0.0.1",
				port: 0,
				tls: backend === "native" ? tls : { allowSelfSigned: true },
				wasmModule: noWasm,
				wasmBind: async () => relay.a,
				onSession: () => {},
				[container]: value,
			} as never),
	})),
];

async function refusal(call: () => unknown): Promise<string> {
	try {
		const result = await call();
		const closable = result as { close?: () => unknown } | undefined;
		await closable?.close?.();
		return "accepted";
	} catch (error) {
		if (!(error instanceof WebTransportError)) {
			return `threw ${(error as Error)?.name}: ${(error as Error)?.message}`;
		}
		return `${error.code}: ${error.message}`;
	}
}

for (const entry of ENTRY_POINTS) {
	describe.skipIf(entry.engine !== "native" && !wasmAvailable)(
		`${entry.engine} ${entry.name}`,
		() => {
			for (const container of entry.containers) {
				test(`refuses every non-object ${container}`, async () => {
					const results: Record<string, string> = {};
					const want: Record<string, string> = {};
					for (const [label, value] of BAD_SHAPES) {
						results[label] = await refusal(() => entry.call(container, value));
						want[label] =
							`${E_INVALID_ARGUMENT}: ${E_INVALID_ARGUMENT}: ${container} must ${value === null ? "not be null" : "be an object"}`;
					}
					expect(results).toStrictEqual(want);
				});
			}
		},
	);
}

// The options object and a server's `tls` are required: leaving either out
// is the same refusal as passing `null`, never a TypeError from reading it.
describe("required server containers", () => {
	const servers: [string, (opts: unknown) => unknown][] = [
		["root createServer", (opts) => createServer(opts as never)],
		["wasm createServer", (opts) => createWasmPlugServer(opts as never)],
		["/portable createServer", (opts) => createPortableServer(opts as never)],
	];
	for (const [name, create] of servers) {
		test(`${name} with no options or no tls is E_INVALID_ARGUMENT`, async () => {
			const refusal = async (opts: unknown) => {
				try {
					await create(opts);
					return "accepted";
				} catch (error) {
					const e = error as WebTransportError;
					return e instanceof WebTransportError
						? `${e.code}: ${e.message}`
						: `${(error as Error).name}: ${(error as Error).message}`;
				}
			};
			expect(await refusal(undefined)).toBe(
				`${E_INVALID_ARGUMENT}: E_INVALID_ARGUMENT: options must be an object`,
			);
			expect(await refusal({ port: 0, onSession: () => {} })).toBe(
				`${E_INVALID_ARGUMENT}: E_INVALID_ARGUMENT: tls must be an object`,
			);
		});
	}
});
