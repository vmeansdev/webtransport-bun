/**
 * A wasm client `ticketStore` is checked before anything is dialed: it must
 * have `take()` and `put()`, and it only does something with `enable0Rtt:
 * true`. Until 1.0.0 any value was accepted, a store without `enable0Rtt` was
 * never called, and a store that was not one failed later in
 * `manager.close()` with a raw `TypeError`.
 */

import { describe, expect, test } from "bun:test";
import {
	E_INVALID_ARGUMENT,
	WebTransportError,
} from "../../../src/shared/errors.js";
import {
	connectWasm,
	connectWasmUnified,
	createUnifiedClient,
	createWasmServer,
	MemoryTicketStoreHost,
	normalizeWasmEndpointOptions,
	serveOverUdp,
	validateWasmConnectOptions,
} from "../../../src/wasm/api.js";
import type { WasmModule } from "../../../src/wasm/endpoint/endpoint.js";
import { createServer as createWasmRootServer } from "../../../src/wasm/server/wasm-create-server.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";

// Every case is refused before the module is touched.
const noWasm = {} as WasmModule;
const relay = new InMemoryRelay();

async function refusal(call: () => unknown): Promise<unknown> {
	try {
		await call();
		return "accepted";
	} catch (error) {
		if (!(error instanceof WebTransportError)) return String(error);
		return { code: error.code, message: error.message };
	}
}

const invalid = (message: string) => ({
	code: E_INVALID_ARGUMENT,
	message: `E_INVALID_ARGUMENT: ${message}`,
});
const NOT_A_STORE =
	"ticketStore must be an object with take() and put() methods";
const NEEDS_0RTT = "ticketStore requires enable0Rtt: true";

const entryPoints: [string, (opts: Record<string, unknown>) => unknown][] = [
	["validateWasmConnectOptions", (opts) => validateWasmConnectOptions(opts)],
	[
		"connectWasm",
		(opts) =>
			connectWasm(noWasm, relay.a, "localhost", undefined, undefined, opts),
	],
	[
		"connectWasmUnified",
		(opts) =>
			connectWasmUnified(
				noWasm,
				relay.a,
				"localhost",
				undefined,
				undefined,
				opts,
			),
	],
	[
		"createUnifiedClient",
		(opts) =>
			createUnifiedClient({
				kind: "wasm",
				wasm: noWasm,
				udp: relay.a,
				authority: "localhost",
				...opts,
			}),
	],
];

for (const [name, call] of entryPoints) {
	describe(name, () => {
		test("refuses a ticketStore that is not a store", async () => {
			const take = async () => null;
			const put = async () => {};
			for (const ticketStore of [{ put }, { take: 5, put }])
				expect(
					await refusal(() => call({ enable0Rtt: true, ticketStore })),
					"ticketStore requires callable take",
				).toEqual(invalid(NOT_A_STORE));
			expect(
				await refusal(() =>
					call({ enable0Rtt: true, ticketStore: { take, put: 5 } }),
				),
				"ticketStore requires callable put",
			).toEqual(invalid(NOT_A_STORE));
			for (const ticketStore of [
				5,
				"",
				true,
				[],
				{},
				{ take: 5, put: 5 },
				{ take },
				() => {},
			]) {
				expect(
					await refusal(() => call({ enable0Rtt: true, ticketStore })),
				).toEqual(invalid(NOT_A_STORE));
			}
		});

		test("refuses a ticketStore that enable0Rtt does not turn on", async () => {
			for (const enable0Rtt of [undefined, false]) {
				expect(
					await refusal(() =>
						call({ enable0Rtt, ticketStore: new MemoryTicketStoreHost() }),
					),
				).toEqual(invalid(NEEDS_0RTT));
			}
		});
	});
}

test("a store with take() and put() and enable0Rtt is accepted", () => {
	const store = { take: async () => null, put: async () => {} };
	expect(() =>
		validateWasmConnectOptions({
			enable0Rtt: true,
			ticketStore: store as never,
		}),
	).not.toThrow();
	expect(() =>
		validateWasmConnectOptions({
			enable0Rtt: true,
			ticketStore: new MemoryTicketStoreHost(),
		}),
	).not.toThrow();
});

/**
 * `shareProcess0RttTicketStore: true` only chooses where the 0-RTT tickets
 * live, so without `enable0Rtt: true` it is refused like a `ticketStore`, on
 * every wasm entry point that takes the endpoint options, client and server
 * (native has no such option and refuses it as an unknown key). Until 1.0.0
 * it was accepted and did nothing.
 */
describe("shareProcess0RttTicketStore", () => {
	const SHARE_NEEDS_0RTT =
		"shareProcess0RttTicketStore requires enable0Rtt: true";
	const bind = async () => relay.endpoint({ address: "127.0.0.1", port: 9 });
	const shareEntryPoints: [
		string,
		(opts: Record<string, unknown>) => unknown,
	][] = [
		...entryPoints,
		[
			"normalizeWasmEndpointOptions",
			(opts) => normalizeWasmEndpointOptions(opts),
		],
		[
			"createWasmServer",
			(opts) =>
				createWasmServer(
					noWasm,
					relay.a,
					() => {},
					"127.0.0.1:4433",
					"127.0.0.1:0",
					opts,
				),
		],
		[
			"serveOverUdp",
			(opts) =>
				serveOverUdp(noWasm, bind, {
					localPort: 0,
					onSession: () => {},
					...opts,
				}),
		],
		[
			"createServer",
			(opts) =>
				createWasmRootServer({
					port: 0,
					tls: { allowSelfSigned: true },
					wasm: noWasm,
					bind,
					onSession: () => {},
					...opts,
				}),
		],
	];
	for (const [name, call] of shareEntryPoints) {
		test(`${name} refuses it without enable0Rtt`, async () => {
			for (const enable0Rtt of [undefined, false]) {
				expect(
					await refusal(() =>
						call({ enable0Rtt, shareProcess0RttTicketStore: true }),
					),
				).toEqual(invalid(SHARE_NEEDS_0RTT));
			}
		});
	}

	test("false, or true with enable0Rtt, passes the check", () => {
		for (const opts of [
			{ shareProcess0RttTicketStore: false },
			{ enable0Rtt: true, shareProcess0RttTicketStore: true },
		]) {
			expect(() => normalizeWasmEndpointOptions(opts)).not.toThrow();
			expect(() => validateWasmConnectOptions(opts)).not.toThrow();
		}
	});
});
