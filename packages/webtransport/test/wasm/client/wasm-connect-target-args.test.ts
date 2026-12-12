/**
 * The positional connect target of `connectWasm` / `connectWasmUnified` and
 * the matching `createUnifiedClient` keys are checked before anything is
 * dialed, as `createWasmServer` checks its `addr`/`peerAddr`: an `authority`
 * that is not a `host` or `host:port`, and an `addr` or `peerAddr` that is not
 * a socket address, are `E_INVALID_ARGUMENT`, never accepted, `E_INTERNAL`
 * or a trap inside the wasm module. The transport stays the caller's.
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
} from "../../../src/wasm/api.js";
import type { WasmModule } from "../../../src/wasm/endpoint/endpoint.js";
import type { UdpTransport } from "../../../src/wasm/transport/wasm-relay.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const realWasm = wasmAvailable ? await loadWasmModule() : null;

// Every case is refused before the module is touched.
const noWasm = {} as WasmModule;
const ADDR = "127.0.0.1:5000";
const PEER = "127.0.0.1:4433";

function udp(): UdpTransport & { closed: number } {
	const transport = {
		closed: 0,
		send: () => {},
		onPacket: () => {},
		close: () => {
			transport.closed += 1;
		},
	};
	return transport;
}

type Target = { authority: unknown; addr?: unknown; peerAddr?: unknown };

type Call = (target: Target, u: UdpTransport) => unknown;
const ENTRY_POINTS: Record<
	"connectWasm" | "connectWasmUnified" | "createUnifiedClient",
	Call
> = {
	connectWasm: (t, u) =>
		connectWasm(
			noWasm,
			u,
			t.authority as string,
			t.addr as string,
			t.peerAddr as string,
		),
	connectWasmUnified: (t, u) =>
		connectWasmUnified(
			noWasm,
			u,
			t.authority as string,
			t.addr as string,
			t.peerAddr as string,
		),
	createUnifiedClient: (t, u) =>
		createUnifiedClient({
			kind: "wasm",
			wasm: noWasm,
			udp: u,
			authority: t.authority as string,
			...(t.addr === undefined ? {} : { addr: t.addr as string }),
			...(t.peerAddr === undefined ? {} : { peerAddr: t.peerAddr as string }),
		}),
};

async function refusal(
	call: (target: Target, u: UdpTransport) => unknown,
	target: Target,
): Promise<{ code: unknown; message: string; closed: number }> {
	const transport = udp();
	try {
		await call(target, transport);
	} catch (error) {
		expect(error).toBeInstanceOf(WebTransportError);
		const { code, message } = error as WebTransportError;
		return { code, message, closed: transport.closed };
	}
	throw new Error(`accepted ${JSON.stringify(target)}`);
}

const BAD_AUTHORITY = [
	"",
	" ",
	"127.0.0.1:x",
	"[::1",
	"https://localhost",
	"a/b",
	"u@host",
];
const BAD_ADDRESS = [
	"",
	"x",
	"localhost:4433",
	"127.0.0.1:70000",
	"127.0.0.1",
	"[::1",
];

describe("wasm connect target", () => {
	test("createUnifiedClient requires a container, a known kind, and a callable native factory", async () => {
		let calls = 0;
		const create = () => {
			calls++;
		};
		for (const args of [
			undefined,
			null,
			1,
			[],
			{ create },
			{ kind: null, create },
			{ kind: "other", create },
			{ kind: "native" },
			{ kind: "native", create: 3 },
		]) {
			await expect(createUnifiedClient(args as never)).rejects.toMatchObject({
				code: E_INVALID_ARGUMENT,
				name: "WebTransportError",
			});
		}
		expect(calls).toBe(0);
	});

	for (const [name, call] of Object.entries(ENTRY_POINTS)) {
		test(`${name} refuses an authority that is not a host or host:port`, async () => {
			for (const authority of BAD_AUTHORITY) {
				expect(
					await refusal(call, { authority, addr: ADDR, peerAddr: PEER }),
				).toEqual({
					code: E_INVALID_ARGUMENT,
					message: `E_INVALID_ARGUMENT: authority must be a host or host:port such as "localhost:4433", got ${JSON.stringify(authority)}`,
					closed: 0,
				});
			}
			for (const authority of [5, true, {}, new Uint8Array(1)]) {
				expect(
					await refusal(call, { authority, addr: ADDR, peerAddr: PEER }),
				).toEqual({
					code: E_INVALID_ARGUMENT,
					message: "E_INVALID_ARGUMENT: authority must be a string",
					closed: 0,
				});
			}
		});

		test(`${name} refuses an addr or peerAddr that is not a socket address`, async () => {
			for (const bad of [...BAD_ADDRESS, 5, {}]) {
				for (const target of [
					{ authority: "localhost", addr: bad, peerAddr: PEER },
					{ authority: "localhost", addr: ADDR, peerAddr: bad },
				]) {
					const got = await refusal(call, target);
					expect(got.code).toBe(E_INVALID_ARGUMENT);
					expect(got.message).toBe(
						`E_INVALID_ARGUMENT: addr and peerAddr must be socket addresses such as "127.0.0.1:4433" or "[::1]:4433", got ${JSON.stringify(target.addr)} and ${JSON.stringify(target.peerAddr)}`,
					);
					expect(got.closed).toBe(0);
				}
			}
		});
	}

	test("connectWasm refuses a null addr instead of reading it as the default", async () => {
		const got = await refusal(ENTRY_POINTS.connectWasm, {
			authority: "localhost",
			addr: null,
			peerAddr: PEER,
		});
		expect(got.code).toBe(E_INVALID_ARGUMENT);
	});

	test.skipIf(!wasmAvailable)(
		"an engine refusal of the connect that names E_INVALID_ARGUMENT carries that code",
		async () => {
			// The engine's own authority check, reached past the one above.
			const engine = {
				...realWasm,
				wt_connect: () => -1,
				wt_take_last_error: () => "E_INVALID_ARGUMENT: empty authority host",
			} as unknown as WasmModule;
			let caught: unknown;
			try {
				await connectWasm(engine, udp(), "localhost", ADDR, PEER);
			} catch (error) {
				caught = error;
			}
			const { code, message } = caught as WebTransportError;
			expect({ code, message }).toEqual({
				code: E_INVALID_ARGUMENT,
				message: "E_INVALID_ARGUMENT: empty authority host",
			});
		},
	);
});
